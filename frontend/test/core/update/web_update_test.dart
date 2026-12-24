import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/core/update/app_update_provider.dart';
import 'package:netmonitor_app/core/update/web_update_provider.dart';
import 'package:netmonitor_app/shared/widgets/web_update_banner.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _Platform extends WebUpdatePlatform {
  _Platform({this.isSupported = true});

  @override
  final bool isSupported;
  bool answers = true;
  int reloads = 0;

  @override
  Future<bool> reload() async {
    reloads++;
    return answers;
  }
}

class _Clock {
  DateTime now = DateTime(2026, 12, 23, 12);
}

List<Override> _overrides(_Platform platform, String loaded, _Clock clock) =>
    <Override>[
      webUpdatePlatformProvider.overrideWithValue(platform),
      loadedBuildVersionProvider.overrideWithValue(loaded),
      appUpdateClockProvider.overrideWithValue(() => clock.now),
    ];

void _central(ProviderContainer container, String version) => container
    .read(sseServiceProvider.notifier)
    .dispatchForTest(
      SseEvent(
        type: 'system:version',
        data: <String, dynamic>{'version': version},
        timestamp: '2026-12-23T12:00:00Z',
      ),
    );

void main() {
  const old = 'v1.0.1 (aaaaaaa)';
  const fresh = 'v1.0.2 (bbbbbbb)';

  ProviderContainer container({
    _Platform? platform,
    String loaded = old,
    _Clock? clock,
  }) {
    final c = ProviderContainer(
      overrides: _overrides(platform ?? _Platform(), loaded, clock ?? _Clock()),
    );
    addTearDown(c.dispose);
    c.read(webUpdateProvider);
    return c;
  }

  test('avisa só quando a central deixa de ter a versão deste app', () {
    final c = container();
    _central(c, old);
    expect(c.read(webUpdateProvider).shouldShowBanner, isFalse);
    _central(c, fresh);
    expect(c.read(webUpdateProvider).shouldShowBanner, isTrue);
    expect(c.read(webUpdateProvider).versionLabel, 'v1.0.2');
    // A central voltou à versão anterior: não há o que recarregar.
    _central(c, old);
    expect(c.read(webUpdateProvider).shouldShowBanner, isFalse);
    expect(
      c.read(sseServiceProvider).recentEvents,
      isEmpty,
      reason: 'não é notícia para o feed',
    );
  });

  test('sem versão no build, a primeira informada é a de referência', () {
    final c = container(loaded: '');
    _central(c, old);
    expect(c.read(webUpdateProvider).shouldShowBanner, isFalse);
    _central(c, fresh);
    expect(c.read(webUpdateProvider).shouldShowBanner, isTrue);
  });

  test('"Depois" vale por um tempo, e uma versão mais nova avisa na hora', () {
    final clock = _Clock();
    final c = container(clock: clock);
    _central(c, fresh);
    c.read(webUpdateProvider.notifier).snooze();
    _central(c, fresh);
    expect(c.read(webUpdateProvider).shouldShowBanner, isFalse);
    _central(c, 'v1.0.3 (ccccccc)');
    expect(c.read(webUpdateProvider).shouldShowBanner, isTrue);

    c.read(webUpdateProvider.notifier).snooze();
    clock.now = clock.now.add(kWebUpdateSnooze);
    _central(c, 'v1.0.3 (ccccccc)');
    expect(c.read(webUpdateProvider).shouldShowBanner, isTrue);
  });

  test('no app Android não avisa nem suja o feed', () {
    final c = container(platform: _Platform(isSupported: false));
    _central(c, fresh);
    expect(c.read(webUpdateProvider).shouldShowBanner, isFalse);
    expect(c.read(sseServiceProvider).recentEvents, isEmpty);
  });

  testWidgets('recarrega só depois de confirmar e diz quando não deu', (
    tester,
  ) async {
    tester.view.physicalSize = const Size(360, 800);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final platform = _Platform()..answers = false;
    await tester.pumpWidget(
      ProviderScope(
        overrides: _overrides(platform, old, _Clock()),
        child: MaterialApp(
          theme: AppTheme.dark(),
          home: const Scaffold(body: WebUpdateBanner()),
        ),
      ),
    );
    final c = ProviderScope.containerOf(
      tester.element(find.byType(WebUpdateBanner)),
    );
    _central(c, fresh);
    await tester.pumpAndSettle();
    expect(find.textContaining('atualizado para v1.0.2'), findsOneWidget);
    expect(platform.reloads, 0);

    await tester.tap(find.text('Recarregar'));
    await tester.pumpAndSettle();
    expect(find.textContaining('ainda não salvou'), findsOneWidget);
    await tester.tap(find.text('Agora não'));
    await tester.pumpAndSettle();
    expect(platform.reloads, 0);

    await tester.tap(find.text('Recarregar'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Recarregar agora'));
    await tester.pumpAndSettle();
    expect(platform.reloads, 1);
    expect(find.textContaining('não respondeu'), findsOneWidget);

    await tester.tap(find.text('Depois'));
    await tester.pumpAndSettle();
    expect(find.text('Recarregar'), findsNothing);
  });
}
