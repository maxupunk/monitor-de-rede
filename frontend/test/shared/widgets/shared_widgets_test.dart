import 'package:fl_chart/fl_chart.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/navigation/nav_models.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

import '../../features/core/support/fake_core_api.dart';

Widget _app(Widget child) => MaterialApp(
  theme: AppTheme.light(),
  home: Scaffold(body: child),
);

void main() {
  testWidgets('gráfico só com negativos (dBm) não corta a linha', (
    tester,
  ) async {
    await tester.pumpWidget(
      _app(
        const MetricLineChart(
          series: <MetricLineSeries>[
            MetricLineSeries(
              name: 'Sinal',
              points: <MetricSeriesPoint>[
                MetricSeriesPoint(x: 0, y: -80),
                MetricSeriesPoint(x: 1, y: -50),
              ],
            ),
          ],
        ),
      ),
    );
    final data = tester.widget<LineChart>(find.byType(LineChart)).data;
    expect(data.minY, -80);
    expect(data.maxY, greaterThanOrEqualTo(-50));
  });

  testWidgets('confirmação longa cabe numa tela baixa', (tester) async {
    tester.view
      ..devicePixelRatio = 1
      ..physicalSize = const Size(360, 400);
    addTearDown(tester.view.reset);
    await tester.pumpWidget(
      _app(
        Builder(
          builder: (context) => TextButton(
            onPressed: () => showConfirmActionDialog(
              context: context,
              title: 'Remover?',
              message: List<String>.filled(60, 'consequência').join(' '),
            ),
            child: const Text('abrir'),
          ),
        ),
      ),
    );
    await tester.tap(find.text('abrir'));
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
    expect(find.text('Confirmar').hitTestable(), findsOneWidget);
  });

  testWidgets('falha ao salvar o menu aparece dentro da folha', (tester) async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'PUT /me/menu': (_) => const FakeFailure('Menu recusado.'),
    });
    await tester.pumpWidget(
      ProviderScope(
        overrides: [apiClientProvider.overrideWithValue(api.client())],
        child: _app(
          const SingleChildScrollView(
            child: MenuCustomizeSheetBody(
              leaves: <NavLeafWithSection>[
                NavLeafWithSection(
                  section: 'Monitoramento',
                  leaf: NavLeaf(
                    title: 'Alertas',
                    icon: Icons.notifications,
                    area: ProductArea.core,
                    to: '/alerts',
                  ),
                ),
              ],
              initialPrefs: MenuPrefs.empty,
            ),
          ),
        ),
      ),
    );
    await tester.tap(find.text('Salvar menu'));
    await tester.pumpAndSettle();
    expect(
      find.descendant(
        of: find.byType(MenuCustomizeSheetBody),
        matching: find.text('Menu recusado.'),
      ),
      findsOneWidget,
    );
  });

  testWidgets('cartão de escolha diz ao leitor de tela que está escolhido', (
    tester,
  ) async {
    final handle = tester.ensureSemantics();
    await tester.pumpWidget(
      _app(ChoiceCard(title: 'Na mesma rede', selected: true, onTap: () {})),
    );
    expect(
      tester.getSemantics(find.byType(ChoiceCard)),
      isSemantics(isButton: true, isSelected: true, isEnabled: true),
    );
    handle.dispose();
  });
}
