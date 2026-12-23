import 'package:material_ui/material_ui.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

const _labels = <String>[
  'Visão geral',
  'Containers',
  'Projetos',
  'Volumes',
  'Redes',
  'Imagens',
  'Atualizações',
  'Migrações',
  'Histórico',
];

List<AppTabItem> _items() => <AppTabItem>[
  for (final label in _labels) AppTabItem(label: label, icon: Icons.tab),
];

Future<void> _pump(WidgetTester tester, double width, Widget child) {
  return tester.pumpWidget(
    MaterialApp(
      theme: AppTheme.dark(),
      home: Scaffold(
        body: Align(
          alignment: Alignment.topLeft,
          child: SizedBox(width: width, child: child),
        ),
      ),
    ),
  );
}

void main() {
  group('AppTabBar', () {
    testWidgets('sem estouro não mostra setas', (tester) async {
      await _pump(
        tester,
        800,
        AppTabBar(
          tabs: _items().take(3).toList(),
          selectedIndex: 0,
          onSelected: (_) {},
        ),
      );
      await tester.pumpAndSettle();

      expect(find.byTooltip('Mais abas'), findsNothing);
      expect(find.byTooltip('Abas anteriores'), findsNothing);
    });

    testWidgets('o leitor de tela consegue abrir a aba', (tester) async {
      final handle = tester.ensureSemantics();
      var selected = 0;
      await _pump(
        tester,
        800,
        AppTabBar(
          tabs: _items().take(3).toList(),
          selectedIndex: 0,
          onSelected: (i) => selected = i,
        ),
      );
      await tester.pumpAndSettle();

      final node = tester.getSemantics(find.bySemanticsLabel('Projetos'));
      expect(
        node,
        isSemantics(label: 'Projetos', isButton: true, hasTapAction: true),
      );
      tester.semantics.tap(find.semantics.byLabel('Projetos'));
      expect(selected, 2);
      handle.dispose();
    });

    testWidgets('com estouro, a seta leva até a última aba', (tester) async {
      var selected = 0;
      await _pump(
        tester,
        420,
        StatefulBuilder(
          builder: (context, setState) => AppTabBar(
            tabs: _items(),
            selectedIndex: selected,
            onSelected: (i) => setState(() => selected = i),
          ),
        ),
      );
      await tester.pumpAndSettle();

      expect(find.byTooltip('Mais abas'), findsOneWidget);
      expect(find.byTooltip('Abas anteriores'), findsNothing);

      for (
        var i = 0;
        i < 10 && find.byTooltip('Mais abas').evaluate().isNotEmpty;
        i++
      ) {
        await tester.tap(find.byTooltip('Mais abas'));
        await tester.pumpAndSettle();
      }

      expect(find.byTooltip('Mais abas'), findsNothing);
      expect(find.byTooltip('Abas anteriores'), findsOneWidget);

      await tester.tap(find.text('Histórico'));
      await tester.pumpAndSettle();
      expect(selected, _labels.length - 1);
    });

    testWidgets('aba selecionada fora da vista é trazida para a vista', (
      tester,
    ) async {
      await _pump(
        tester,
        420,
        AppTabBar(
          tabs: _items(),
          selectedIndex: _labels.length - 1,
          onSelected: (_) {},
        ),
      );
      await tester.pumpAndSettle();

      final tab = tester.getRect(find.text('Histórico'));
      expect(tab.right, lessThanOrEqualTo(420));
      expect(find.byTooltip('Abas anteriores'), findsOneWidget);
    });

    testWidgets('sincroniza com o TabController', (tester) async {
      final controller = TabController(length: _labels.length, vsync: tester);
      addTearDown(controller.dispose);
      await _pump(
        tester,
        800,
        AppTabBar(controller: controller, tabs: _items()),
      );

      await tester.tap(find.text('Volumes'));
      await tester.pumpAndSettle();
      expect(controller.index, 3);
    });

    testWidgets('mostra o contador da aba', (tester) async {
      await _pump(
        tester,
        800,
        AppTabBar(
          tabs: const <AppTabItem>[
            AppTabItem(label: 'Containers', count: 32),
            AppTabItem(label: 'Histórico'),
          ],
          selectedIndex: 0,
          onSelected: (_) {},
        ),
      );
      expect(find.text('32'), findsOneWidget);
    });
  });

  testWidgets('revelar a aba selecionada não rola a página', (tester) async {
    final page = ScrollController();
    addTearDown(page.dispose);
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ListView(
            controller: page,
            children: <Widget>[
              const SizedBox(height: 450),
              AppTabBar(
                selectedIndex: 9,
                onSelected: (_) {},
                tabs: <AppTabItem>[
                  for (var i = 0; i < 10; i++)
                    AppTabItem(label: 'Aba longa $i'),
                ],
              ),
              const SizedBox(height: 2000),
            ],
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(page.offset, 0);
    expect(find.text('Aba longa 9').hitTestable(), findsOneWidget);
  });
}
