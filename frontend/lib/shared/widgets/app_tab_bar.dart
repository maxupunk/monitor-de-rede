import 'package:flutter/gestures.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/shared/widgets/pinned_sliver_header.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Uma aba da [AppTabBar]: rótulo, ícone opcional e contador opcional.
@immutable
class AppTabItem {
  const AppTabItem({
    required this.label,
    this.icon,
    this.count,
    this.countTone = SemanticTone.primary,
    this.tone,
  });

  final String label;
  final IconData? icon;

  /// Número exibido num selo ao lado do rótulo (ex.: quantidade de itens).
  final int? count;
  final SemanticTone countTone;

  /// Destaque próprio da aba, desenhado como caixa. Usado para as abas que
  /// vêm de plugin (`SemanticTone.plugin`, AGENTS.md §12).
  final SemanticTone? tone;
}

/// Barra de abas canônica do app (o padrão de `/devices/{id}`).
///
/// Sempre rolável e alinhada à esquerda: as abas nunca são espremidas nem
/// cortadas sem aviso. Quando não cabem, aparecem setas nas bordas com
/// esmaecimento, a roda do mouse rola a barra e a aba selecionada é trazida
/// para a vista.
///
/// Funciona em dois modos:
/// * com [controller] (ou um `DefaultTabController` acima), sincronizada com
///   um `TabBarView`;
/// * com [selectedIndex] + [onSelected], para navegação por rota ou estado.
class AppTabBar extends StatefulWidget {
  const AppTabBar({
    super.key,
    required this.tabs,
    this.controller,
    this.selectedIndex,
    this.onSelected,
    this.accentTone = SemanticTone.primary,
    this.height = defaultHeight,
    this.backgroundColor,
  });

  /// Altura padrão da barra (e do cabeçalho fixo de [AppTabBar.pinned]).
  static const double defaultHeight = 48;

  final List<AppTabItem> tabs;
  final TabController? controller;
  final int? selectedIndex;
  final ValueChanged<int>? onSelected;

  /// Cor da aba selecionada e do indicador.
  final SemanticTone accentTone;
  final double height;

  /// Fundo atrás das setas de rolagem: o mesmo da superfície onde a barra
  /// está (padrão: o fundo da página; em diálogo, a cor do diálogo).
  final Color? backgroundColor;

  /// A barra fixada no topo de um `CustomScrollView`/`NestedScrollView`.
  static Widget pinned({
    Key? key,
    required List<AppTabItem> tabs,
    TabController? controller,
    int? selectedIndex,
    ValueChanged<int>? onSelected,
    SemanticTone accentTone = SemanticTone.primary,
  }) {
    return SliverPersistentHeader(
      key: key,
      pinned: true,
      delegate: PinnedSliverHeaderDelegate(
        height: defaultHeight,
        bottomBorder: true,
        child: AppTabBar(
          tabs: tabs,
          controller: controller,
          selectedIndex: selectedIndex,
          onSelected: onSelected,
          accentTone: accentTone,
          height: defaultHeight - 1,
        ),
      ),
    );
  }

  @override
  State<AppTabBar> createState() => _AppTabBarState();
}

class _AppTabBarState extends State<AppTabBar> {
  final ScrollController _scroll = ScrollController();
  List<GlobalKey> _keys = const <GlobalKey>[];
  TabController? _controller;
  bool _canBack = false;
  bool _canForward = false;
  int? _lastRevealed;

  @override
  void initState() {
    super.initState();
    _syncKeys();
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _attachController();
  }

  @override
  void didUpdateWidget(covariant AppTabBar oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.tabs.length != widget.tabs.length) _syncKeys();
    if (oldWidget.controller != widget.controller) _attachController();
  }

  @override
  void dispose() {
    _controller?.removeListener(_onControllerChanged);
    _scroll.dispose();
    super.dispose();
  }

  void _syncKeys() {
    _keys = List<GlobalKey>.generate(widget.tabs.length, (_) => GlobalKey());
  }

  void _attachController() {
    final next = widget.controller ?? DefaultTabController.maybeOf(context);
    if (identical(next, _controller)) return;
    _controller?.removeListener(_onControllerChanged);
    _controller = next;
    _controller?.addListener(_onControllerChanged);
  }

  void _onControllerChanged() {
    if (mounted) setState(() {});
  }

  int get _selected {
    final raw = _controller?.index ?? widget.selectedIndex ?? 0;
    if (widget.tabs.isEmpty) return 0;
    return raw.clamp(0, widget.tabs.length - 1);
  }

  void _select(int index) {
    _controller?.animateTo(index);
    widget.onSelected?.call(index);
  }

  void _updateOverflow(ScrollMetrics metrics) {
    final back = metrics.pixels > metrics.minScrollExtent + 0.5;
    final forward = metrics.pixels < metrics.maxScrollExtent - 0.5;
    if (back != _canBack || forward != _canForward) {
      setState(() {
        _canBack = back;
        _canForward = forward;
      });
    }
  }

  void _scrollBy(double direction) {
    if (!_scroll.hasClients) return;
    final position = _scroll.position;
    final target =
        (position.pixels + direction * position.viewportDimension * 0.7).clamp(
          position.minScrollExtent,
          position.maxScrollExtent,
        );
    _scroll.animateTo(
      target,
      duration: const Duration(milliseconds: 250),
      curve: Curves.easeOutCubic,
    );
  }

  /// Roda vertical do mouse sobre a barra rola as abas, só quando há o que
  /// rolar (senão a página continua rolando normalmente).
  void _onPointerSignal(PointerSignalEvent event) {
    if (event is! PointerScrollEvent || !_scroll.hasClients) return;
    if (!_canBack && !_canForward) return;
    final delta = event.scrollDelta.dx != 0
        ? event.scrollDelta.dx
        : event.scrollDelta.dy;
    if (delta == 0) return;
    GestureBinding.instance.pointerSignalResolver.register(event, (_) {
      final position = _scroll.position;
      _scroll.jumpTo(
        (position.pixels + delta).clamp(
          position.minScrollExtent,
          position.maxScrollExtent,
        ),
      );
    });
  }

  void _revealSelected(int index) {
    if (_lastRevealed == index) return;
    final first = _lastRevealed == null;
    _lastRevealed = index;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      final ctx = index < _keys.length ? _keys[index].currentContext : null;
      final tab = ctx?.findRenderObject();
      if (!mounted || tab == null || !_scroll.hasClients) return;
      // Só a barra: `Scrollable.ensureVisible` rolaria a página junto.
      _scroll.position.ensureVisible(
        tab,
        alignment: 0.5,
        duration: first ? Duration.zero : const Duration(milliseconds: 250),
        curve: Curves.easeOutCubic,
      );
    });
  }

  @override
  Widget build(BuildContext context) {
    final selected = _selected;
    _revealSelected(selected);
    final scheme = context.colorScheme;
    final accent = context.semanticColors.resolve(widget.accentTone, scheme);
    final background =
        widget.backgroundColor ?? Theme.of(context).scaffoldBackgroundColor;

    final strip = NotificationListener<ScrollMetricsNotification>(
      onNotification: (n) {
        _updateOverflow(n.metrics);
        return false;
      },
      child: NotificationListener<ScrollUpdateNotification>(
        onNotification: (n) {
          _updateOverflow(n.metrics);
          return false;
        },
        child: ScrollConfiguration(
          behavior: ScrollConfiguration.of(context).copyWith(
            scrollbars: false,
            dragDevices: PointerDeviceKind.values.toSet(),
          ),
          child: SingleChildScrollView(
            controller: _scroll,
            scrollDirection: Axis.horizontal,
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                for (var i = 0; i < widget.tabs.length; i++)
                  _AppTab(
                    key: _keys[i],
                    item: widget.tabs[i],
                    selected: i == selected,
                    accent: accent,
                    onTap: () => _select(i),
                  ),
              ],
            ),
          ),
        ),
      ),
    );

    return SizedBox(
      height: widget.height,
      child: Listener(
        onPointerSignal: _onPointerSignal,
        child: Stack(
          children: <Widget>[
            Positioned.fill(child: strip),
            if (_canBack)
              Positioned(
                left: 0,
                top: 0,
                bottom: 0,
                child: _OverflowArrow(
                  icon: Icons.chevron_left,
                  tooltip: 'Abas anteriores',
                  background: background,
                  fadeToRight: true,
                  onPressed: () => _scrollBy(-1),
                ),
              ),
            if (_canForward)
              Positioned(
                right: 0,
                top: 0,
                bottom: 0,
                child: _OverflowArrow(
                  icon: Icons.chevron_right,
                  tooltip: 'Mais abas',
                  background: background,
                  fadeToRight: false,
                  onPressed: () => _scrollBy(1),
                ),
              ),
          ],
        ),
      ),
    );
  }
}

class _AppTab extends StatelessWidget {
  const _AppTab({
    super.key,
    required this.item,
    required this.selected,
    required this.accent,
    required this.onTap,
  });

  final AppTabItem item;
  final bool selected;
  final SemanticColorPair accent;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final tone = item.tone == null
        ? null
        : context.semanticColors.resolve(item.tone!, scheme);
    final indicator = tone?.foreground ?? accent.foreground;
    final fg = tone != null
        ? (selected ? tone.onContainer : tone.foreground)
        : (selected ? accent.foreground : scheme.onSurfaceVariant);
    final count = item.count;
    final countColors = count == null
        ? null
        : context.semanticColors.resolve(item.countTone, scheme);

    Widget content = Row(
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        if (item.icon != null) ...<Widget>[
          Icon(item.icon, size: 17, color: fg),
          const SizedBox(width: 6),
        ],
        Text(
          item.label,
          maxLines: 1,
          softWrap: false,
          style: TextStyle(
            fontWeight: selected ? FontWeight.w800 : FontWeight.w600,
            color: fg,
          ),
        ),
        if (countColors != null) ...<Widget>[
          const SizedBox(width: 6),
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 1),
            decoration: BoxDecoration(
              color: countColors.container,
              borderRadius: BorderRadius.circular(999),
            ),
            child: Text(
              '$count',
              style: TextStyle(
                fontSize: 11,
                fontWeight: FontWeight.w800,
                color: countColors.onContainer,
              ),
            ),
          ),
        ],
      ],
    );

    if (tone != null) {
      content = Container(
        padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
        decoration: BoxDecoration(
          color: selected ? tone.container : Colors.transparent,
          borderRadius: BorderRadius.circular(8),
          border: Border.all(color: selected ? tone.foreground : tone.border),
        ),
        child: content,
      );
    }

    return Semantics(
      selected: selected,
      button: true,
      label: count == null ? item.label : '${item.label} ($count)',
      // `excludeSemantics` tira também o toque do `InkWell`: sem repeti-lo
      // aqui, o leitor de tela anunciava a aba e não conseguia abri-la.
      onTap: onTap,
      excludeSemantics: true,
      child: InkWell(
        onTap: onTap,
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 12),
          alignment: Alignment.center,
          decoration: BoxDecoration(
            border: Border(
              bottom: BorderSide(
                width: 3,
                color: selected ? indicator : Colors.transparent,
              ),
            ),
          ),
          child: content,
        ),
      ),
    );
  }
}

class _OverflowArrow extends StatelessWidget {
  const _OverflowArrow({
    required this.icon,
    required this.tooltip,
    required this.background,
    required this.fadeToRight,
    required this.onPressed,
  });

  final IconData icon;
  final String tooltip;
  final Color background;
  final bool fadeToRight;
  final VoidCallback onPressed;

  @override
  Widget build(BuildContext context) {
    final solid = background;
    final clear = background.withValues(alpha: 0);
    final button = Container(
      color: solid,
      alignment: Alignment.center,
      child: IconButton(
        tooltip: tooltip,
        visualDensity: VisualDensity.compact,
        color: context.colorScheme.primary,
        icon: Icon(icon),
        onPressed: onPressed,
      ),
    );
    final fade = IgnorePointer(
      child: Container(
        width: 24,
        decoration: BoxDecoration(
          gradient: LinearGradient(
            colors: fadeToRight ? <Color>[solid, clear] : <Color>[clear, solid],
          ),
        ),
      ),
    );
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: fadeToRight ? <Widget>[button, fade] : <Widget>[fade, button],
    );
  }
}
