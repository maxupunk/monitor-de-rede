import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/deploy_build_dialogs.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

const String _sampleBuildError =
    'A imagem vx-academia-web não compilou: > [build 3/5] RUN flutter pub get: '
    'Because vx_academia requires SDK version ^3.14.0, version solving failed. '
    '| ERROR: failed to solve: process "/bin/sh -c flutter pub get" did not '
    'complete successfully: exit code: 1';

DeployServerBuildView _build({String status = 'failed', String? error}) =>
    DeployServerBuildView(
      id: 9,
      applicationId: 1,
      application: 'VX-academia',
      reference: 'main',
      commitSha: '8514f5a000000000000000000000000000000000',
      shortSha: '8514f5a',
      trigger: 'manual',
      status: status,
      stage: 'build',
      noCache: false,
      images: const <DeployStoredImage>[],
      error: error,
      durationMs: 204000,
      createdAt: '2026-12-05T19:00:00Z',
    );

class _FakeBuildDeploysNotifier extends DeploysNotifier {
  _FakeBuildDeploysNotifier(this._initial);

  final DeploysState _initial;

  @override
  DeploysState build() => _initial;

  @override
  Future<void> openBuildConsole(int buildId) async {}

  @override
  void closeBuildConsole(int buildId) {}
}

Future<void> _openBuildDialog(
  WidgetTester tester, {
  required DeployServerBuildView build,
  Size viewportSize = const Size(1280, 1200),
  ThemeData? theme,
}) async {
  tester.view.physicalSize = viewportSize;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);

  final notifier = _FakeBuildDeploysNotifier(
    DeploysState(
      builds: <int, DeployServerBuildView>{build.id: build},
      buildConsoles: <int, List<String>>{
        build.id: const <String>['#12 96.08 Resolving dependencies...'],
      },
      buildsLoaded: true,
    ),
  );

  await tester.pumpWidget(
    ProviderScope(
      overrides: <Override>[deploysProvider.overrideWith(() => notifier)],
      child: MaterialApp(
        theme: theme ?? AppTheme.dark(),
        home: Scaffold(
          body: Builder(
            builder: (context) => TextButton(
              onPressed: () => showDeployBuildDialog(
                context,
                buildId: build.id,
                canAdmin: true,
              ),
              child: const Text('abrir'),
            ),
          ),
        ),
      ),
    ),
  );

  await tester.tap(find.text('abrir'));
  await tester.pumpAndSettle();
}

void main() {
  group('DeployBuildDialog — card de erro da compilação', () {
    testWidgets(
      'exibe botão Copiar erro no card de erro, copia o texto exato e mostra SnackBar',
      (tester) async {
        String? copiedText;
        tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          SystemChannels.platform,
          (call) async {
            if (call.method == 'Clipboard.setData') {
              copiedText = (call.arguments as Map)['text'] as String?;
            }
            return null;
          },
        );
        addTearDown(
          () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
            SystemChannels.platform,
            null,
          ),
        );

        await _openBuildDialog(tester, build: _build(error: _sampleBuildError));

        expect(find.text('Compilação #9'), findsOneWidget);
        expect(find.text('Erro na compilação'), findsOneWidget);
        expect(find.text(_sampleBuildError), findsOneWidget);

        final errorPanel = find.byWidgetPredicate(
          (widget) =>
              widget is NestedPanel && widget.tone == SemanticTone.error,
        );
        expect(errorPanel, findsOneWidget);

        final copyButton = find.descendant(
          of: errorPanel,
          matching: find.text('Copiar erro'),
        );
        expect(copyButton, findsOneWidget);

        await tester.tap(copyButton);
        await tester.pumpAndSettle();

        expect(copiedText, _sampleBuildError);
        expect(
          find.text('Erro copiado para a área de transferência.'),
          findsOneWidget,
        );
      },
    );

    testWidgets(
      'oculta o card de erro e o botão Copiar erro quando não há erro',
      (tester) async {
        await _openBuildDialog(
          tester,
          build: _build(status: 'succeeded', error: null),
        );

        expect(find.text('Erro na compilação'), findsNothing);
        expect(find.text('Copiar erro'), findsNothing);
      },
    );

    testWidgets(
      'mantém o card de erro responsivo em tela estreita e tema claro sem overflow',
      (tester) async {
        await _openBuildDialog(
          tester,
          build: _build(error: _sampleBuildError),
          viewportSize: const Size(360, 800),
          theme: AppTheme.light(),
        );

        expect(find.text('Erro na compilação'), findsOneWidget);
        expect(find.text('Copiar erro'), findsOneWidget);
        expect(find.text(_sampleBuildError), findsOneWidget);
        expect(tester.takeException(), isNull);
      },
    );
  });
}
