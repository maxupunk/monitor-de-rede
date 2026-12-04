import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/areas/area_contribution.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

String _lines(int count) =>
    List<String>.generate(count, (i) => 'linha ${i + 1}').join('\n');

/// O console cresce quando o teste manda, como o SSE faria.
Future<ValueNotifier<String>> _pumpConsole(
  WidgetTester tester, {
  bool followTail = true,
  int initialLines = 80,
}) async {
  final code = ValueNotifier<String>(_lines(initialLines));
  addTearDown(code.dispose);
  await tester.pumpWidget(
    ProviderScope(
      child: MaterialApp(
        theme: AppTheme.light(),
        home: Scaffold(
          body: ValueListenableBuilder<String>(
            valueListenable: code,
            builder: (context, value, child) => CodeViewer(
              title: 'Console',
              code: value,
              maxHeight: 200,
              followTail: followTail,
            ),
          ),
        ),
      ),
    ),
  );
  await tester.pumpAndSettle();
  return code;
}

ScrollPosition _verticalPosition(WidgetTester tester) {
  return tester
      .state<ScrollableState>(
        find
            .byWidgetPredicate(
              (w) => w is Scrollable && w.axisDirection == AxisDirection.down,
            )
            .first,
      )
      .position;
}

void main() {
  testWidgets('acompanha a última linha quando chega linha nova', (
    tester,
  ) async {
    final code = await _pumpConsole(tester);
    var position = _verticalPosition(tester);
    expect(position.maxScrollExtent, greaterThan(0));
    expect(position.pixels, position.maxScrollExtent);

    code.value = _lines(160);
    await tester.pumpAndSettle();
    position = _verticalPosition(tester);
    expect(position.pixels, position.maxScrollExtent);
    expect(find.text('Ir para o fim'), findsNothing);
  });

  testWidgets('quem rolou para cima não é arrancado; "Ir para o fim" retoma', (
    tester,
  ) async {
    final code = await _pumpConsole(tester);
    _verticalPosition(tester).jumpTo(0);
    await tester.pumpAndSettle();
    expect(find.text('Ir para o fim'), findsOneWidget);

    code.value = _lines(160);
    await tester.pumpAndSettle();
    final position = _verticalPosition(tester);
    expect(position.pixels, 0, reason: 'leitura não é interrompida');
    expect(find.text('Novas linhas · Ir para o fim'), findsOneWidget);

    await tester.tap(find.text('Novas linhas · Ir para o fim'));
    await tester.pumpAndSettle();
    expect(
      _verticalPosition(tester).pixels,
      _verticalPosition(tester).maxScrollExtent,
    );
    expect(find.textContaining('Ir para o fim'), findsNothing);

    code.value = _lines(240);
    await tester.pumpAndSettle();
    expect(
      _verticalPosition(tester).pixels,
      _verticalPosition(tester).maxScrollExtent,
      reason: 'acompanhamento retomado',
    );
  });

  testWidgets('sem followTail, código fica no topo', (tester) async {
    final code = await _pumpConsole(tester, followTail: false);
    expect(_verticalPosition(tester).pixels, 0);
    code.value = _lines(160);
    await tester.pumpAndSettle();
    expect(_verticalPosition(tester).pixels, 0);
    expect(find.textContaining('Ir para o fim'), findsNothing);
  });

  group('barras de rolagem nas bordas do console', () {
    Future<void> pumpStatic(WidgetTester tester, String code) async {
      await tester.pumpWidget(
        ProviderScope(
          child: MaterialApp(
            theme: AppTheme.light(),
            home: Scaffold(
              body: CodeViewer(title: 'Console', code: code, maxHeight: 200),
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
    }

    Finder scrollbarOf(Axis axis) => find.byWidgetPredicate(
      (w) =>
          w is Scrollbar &&
          w.controller != null &&
          w.controller!.hasClients &&
          w.controller!.position.axis == axis,
    );

    /// A primeira é a do console; o `SelectableText` tem a sua, interna.
    Finder scrollableOf(AxisDirection direction) => find
        .byWidgetPredicate(
          (w) => w is Scrollable && w.axisDirection == direction,
        )
        .first;

    /// A barra vertical e a viewport vão até a borda direita do console
    /// (descontada a borda de 1 px), e a horizontal até a borda de baixo.
    void expectAtEdges(WidgetTester tester) {
      final console = tester.getRect(find.byType(CodeViewer));
      final vertical = tester.getRect(scrollbarOf(Axis.vertical));
      final horizontal = tester.getRect(scrollbarOf(Axis.horizontal));
      final viewport = tester.getRect(scrollableOf(AxisDirection.down));
      expect(vertical.right, moreOrLessEquals(console.right - 1));
      expect(viewport.right, moreOrLessEquals(console.right - 1));
      expect(vertical.width, moreOrLessEquals(console.width - 2));
      expect(horizontal.bottom, moreOrLessEquals(console.bottom - 1));
      expect(horizontal.right, moreOrLessEquals(console.right - 1));
    }

    testWidgets('linhas curtas num console largo: vertical na borda direita', (
      tester,
    ) async {
      await pumpStatic(tester, _lines(80));
      final textWidth = tester.getSize(find.byType(SelectableText)).width;
      final consoleWidth = tester.getSize(find.byType(CodeViewer)).width;
      expect(textWidth, lessThan(consoleWidth / 2), reason: 'linhas curtas');
      expect(_verticalPosition(tester).maxScrollExtent, greaterThan(0));
      expectAtEdges(tester);
    });

    testWidgets(
      'linhas longas rolam na horizontal e a vertical fica na borda',
      (tester) async {
        final long = List<String>.generate(
          80,
          (i) => 'linha ${i + 1} ${'x' * 300}',
        ).join('\n');
        await pumpStatic(tester, long);
        final horizontal = tester
            .state<ScrollableState>(scrollableOf(AxisDirection.right))
            .position;
        expect(horizontal.maxScrollExtent, greaterThan(0));
        expectAtEdges(tester);

        horizontal.jumpTo(horizontal.maxScrollExtent);
        await tester.pumpAndSettle();
        expectAtEdges(tester);
      },
    );
  });

  group('AiLogAnalysisButton no cabeçalho', () {
    Future<void> pumpButton(
      WidgetTester tester, {
      required String content,
      AiLogAnalysisLauncher? launcher,
    }) async {
      await tester.pumpWidget(
        ProviderScope(
          overrides: <Override>[
            aiLogAnalysisLauncherProvider.overrideWith((ref) => launcher),
          ],
          child: MaterialApp(
            theme: AppTheme.light(),
            home: Scaffold(
              body: CodeViewer(
                title: 'Console',
                code: content.isEmpty ? '(Aguardando...)' : content,
                actions: <Widget>[
                  AiLogAnalysisButton(
                    source: 'Compilação #7',
                    content: content,
                    chatPrompt: 'Sobre a compilação #7',
                  ),
                ],
              ),
            ),
          ),
        ),
      );
      await tester.pump();
    }

    testWidgets('fica ao lado de Copiar e manda o console inteiro', (
      tester,
    ) async {
      final requests = <AiLogAnalysisRequest>[];
      await pumpButton(
        tester,
        content: 'npm ERR! boom\nfim',
        launcher: (_, request) async => requests.add(request),
      );
      expect(find.text('Copiar'), findsOneWidget);
      await tester.tap(find.text('Analisar com a IA'));
      await tester.pump();
      expect(requests.single.content, 'npm ERR! boom\nfim');
      expect(requests.single.source, 'Compilação #7');
      expect(requests.single.chatPrompt, 'Sobre a compilação #7');
    });

    testWidgets('console vazio deixa o botão desabilitado', (tester) async {
      final requests = <AiLogAnalysisRequest>[];
      await pumpButton(
        tester,
        content: '',
        launcher: (_, request) async => requests.add(request),
      );
      final button = tester.widget<TextButton>(
        find.ancestor(
          of: find.text('Analisar com a IA'),
          matching: find.byWidgetPredicate((w) => w is TextButton),
        ),
      );
      expect(button.onPressed, isNull);
    });

    testWidgets('sem o Assistente montado, o botão não aparece', (
      tester,
    ) async {
      await pumpButton(tester, content: 'linha');
      expect(find.text('Analisar com a IA'), findsNothing);
      expect(find.text('Copiar'), findsOneWidget);
    });
  });
}
