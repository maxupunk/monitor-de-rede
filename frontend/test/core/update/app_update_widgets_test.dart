import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/navigation/nav_models.dart';
import 'package:netmonitor_app/core/update/app_update_models.dart';
import 'package:netmonitor_app/core/update/app_update_provider.dart';
import 'package:netmonitor_app/core/update/app_version.dart';
import 'package:netmonitor_app/features/core/presentation/settings/widgets/app_update_settings_card.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

final AppUpdateRelease _sampleRelease = AppUpdateRelease(
  tagName: 'v1.2.0',
  version: AppVersion.tryParse('1.2.0')!,
  name: 'NetMonitor v1.2.0',
  body: '### Novidades\n- Atualização automática no Android',
  htmlUrl: 'https://github.com/maxupunk/monitor-de-rede/releases/tag/v1.2.0',
  apkAssetName: 'netmonitor-v1.2.0.apk',
  apkDownloadUrl: 'https://example.test/netmonitor-v1.2.0.apk',
  apkSizeBytes: 25 * 1024 * 1024,
  sha256: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
);

const InstalledAppVersion _installed = InstalledAppVersion(
  versionName: '1.0.0',
  versionCode: 1000000,
);

class _FakeUpdateNotifier extends AppUpdateNotifier {
  _FakeUpdateNotifier(this._initial);

  final AppUpdateState _initial;
  int checkCalls = 0;
  int downloadCalls = 0;
  int cancelCalls = 0;
  int openSettingsCalls = 0;
  int installCalls = 0;
  int dismissCalls = 0;
  bool? lastAutoCheck;

  @override
  AppUpdateState build() => _initial;

  @override
  Future<void> ensureLoaded() async {}

  @override
  Future<void> checkForUpdates({bool manual = true}) async {
    checkCalls++;
  }

  @override
  Future<void> setAutoCheckEnabled(bool enabled) async {
    lastAutoCheck = enabled;
    state = state.copyWith(autoCheckEnabled: enabled);
  }

  @override
  Future<void> dismissBanner() async {
    dismissCalls++;
    state = state.copyWith(dismissedTag: state.availableRelease?.tagName);
  }

  @override
  Future<void> startDownloadAndInstall() async {
    downloadCalls++;
  }

  @override
  void cancelDownload() {
    cancelCalls++;
  }

  @override
  Future<void> openUnknownSourcesSettings() async {
    openSettingsCalls++;
  }

  @override
  Future<void> installDownloadedApk() async {
    installCalls++;
  }
}

Future<_FakeUpdateNotifier> _pumpWithState(
  WidgetTester tester,
  AppUpdateState initialState,
  Widget child, {
  Size size = const Size(420, 860),
  bool settle = true,
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);

  final notifier = _FakeUpdateNotifier(initialState);
  await tester.pumpWidget(
    ProviderScope(
      overrides: <Override>[appUpdateProvider.overrideWith(() => notifier)],
      child: MaterialApp(
        theme: AppTheme.dark(),
        home: Scaffold(body: SingleChildScrollView(child: child)),
      ),
    ),
  );
  if (settle) {
    await tester.pumpAndSettle();
  } else {
    await tester.pump();
  }
  return notifier;
}

void main() {
  group('AppUpdateBanner', () {
    testWidgets(
      'exibe banner quando há atualização e permite abrir ou dispensar',
      (tester) async {
        final notifier = await _pumpWithState(
          tester,
          AppUpdateState(
            isSupported: true,
            status: AppUpdateStatus.available,
            installedVersion: _installed,
            availableRelease: _sampleRelease,
          ),
          const AppUpdateBanner(),
        );

        expect(find.text('Nova versão disponível: v1.2.0'), findsOneWidget);
        expect(find.text('Atualizar'), findsOneWidget);
        expect(find.text('Depois'), findsOneWidget);

        await tester.tap(find.text('Depois'));
        await tester.pumpAndSettle();
        expect(notifier.dismissCalls, 1);
        expect(find.text('Nova versão disponível: v1.2.0'), findsNothing);
      },
    );

    testWidgets(
      'ocupa largura total em tela larga dentro de Column centralizada',
      (tester) async {
        await _pumpWithState(
          tester,
          AppUpdateState(
            isSupported: true,
            status: AppUpdateStatus.available,
            installedVersion: _installed,
            availableRelease: _sampleRelease,
          ),
          const Column(children: <Widget>[AppUpdateBanner()]),
          size: const Size(1000, 800),
        );

        final panelSize = tester.getSize(find.byType(NestedPanel));
        // Padding horizontal padrão de 16 + 16 = 32 px -> largura total 968 px.
        expect(panelSize.width, closeTo(968, 1));
      },
    );

    testWidgets('fica oculto quando a plataforma não é suportada', (
      tester,
    ) async {
      await _pumpWithState(
        tester,
        AppUpdateState(
          isSupported: false,
          status: AppUpdateStatus.available,
          availableRelease: _sampleRelease,
        ),
        const AppUpdateBanner(),
      );

      expect(find.text('Atualizar'), findsNothing);
    });
  });

  group('AppUpdateDialogBody', () {
    testWidgets('exibe estado available com versões, notas, tamanho e ação', (
      tester,
    ) async {
      final notifier = await _pumpWithState(
        tester,
        AppUpdateState(
          isSupported: true,
          status: AppUpdateStatus.available,
          installedVersion: _installed,
          availableRelease: _sampleRelease,
        ),
        const Padding(
          padding: EdgeInsets.all(16),
          child: AppUpdateDialogBody(),
        ),
      );

      expect(find.text('Atual: v1.0.0'), findsOneWidget);
      expect(find.text('Nova: v1.2.0'), findsOneWidget);
      expect(find.text('25 MiB'), findsOneWidget);
      expect(find.text('SHA-256'), findsOneWidget);
      expect(
        find.textContaining('Atualização automática no Android'),
        findsOneWidget,
      );
      expect(find.text('Abrir no GitHub'), findsOneWidget);

      await tester.tap(find.text('Baixar e atualizar'));
      await tester.pumpAndSettle();
      expect(notifier.downloadCalls, 1);
    });

    testWidgets('exibe progresso e botão cancelar durante download', (
      tester,
    ) async {
      final notifier = await _pumpWithState(
        tester,
        AppUpdateState(
          isSupported: true,
          status: AppUpdateStatus.downloading,
          installedVersion: _installed,
          availableRelease: _sampleRelease,
          receivedBytes: 10 * 1024 * 1024,
          totalBytes: 20 * 1024 * 1024,
        ),
        const Padding(
          padding: EdgeInsets.all(16),
          child: AppUpdateDialogBody(),
        ),
      );

      expect(find.text('50%'), findsOneWidget);
      expect(find.text('10 MiB de 20 MiB'), findsOneWidget);
      expect(find.byType(LinearProgressIndicator), findsOneWidget);

      await tester.tap(find.text('Cancelar'));
      await tester.pumpAndSettle();
      expect(notifier.cancelCalls, 1);
    });

    testWidgets('exibe orientação e botão de permissão em awaitingPermission', (
      tester,
    ) async {
      final notifier = await _pumpWithState(
        tester,
        AppUpdateState(
          isSupported: true,
          status: AppUpdateStatus.awaitingPermission,
          installedVersion: _installed,
          availableRelease: _sampleRelease,
          downloadedFilePath: '/cache/apk_updates/netmonitor-v1.2.0.apk',
        ),
        const Padding(
          padding: EdgeInsets.all(16),
          child: AppUpdateDialogBody(),
        ),
      );

      expect(
        find.text('Permitir instalação de fontes desconhecidas'),
        findsOneWidget,
      );
      await tester.tap(find.text('Permitir instalação'));
      await tester.pumpAndSettle();
      expect(notifier.openSettingsCalls, 1);
    });

    testWidgets('exibe estado checking sem afirmar que já está atualizado', (
      tester,
    ) async {
      await _pumpWithState(
        tester,
        const AppUpdateState(
          isSupported: true,
          status: AppUpdateStatus.checking,
          installedVersion: _installed,
        ),
        const Padding(
          padding: EdgeInsets.all(16),
          child: AppUpdateDialogBody(),
        ),
        settle: false,
      );

      expect(find.text('Verificando atualizações...'), findsOneWidget);
      expect(find.byType(LinearProgressIndicator), findsOneWidget);
      expect(
        find.text('Você já está usando a versão mais recente do aplicativo.'),
        findsNothing,
      );
    });

    testWidgets('exibe erro e botão Tentar novamente no estado error', (
      tester,
    ) async {
      final notifier = await _pumpWithState(
        tester,
        AppUpdateState(
          isSupported: true,
          status: AppUpdateStatus.error,
          installedVersion: _installed,
          availableRelease: _sampleRelease,
          errorMessage: 'Falha ao verificar SHA-256.',
        ),
        const Padding(
          padding: EdgeInsets.all(16),
          child: AppUpdateDialogBody(),
        ),
      );

      expect(find.text('Falha ao verificar SHA-256.'), findsOneWidget);
      await tester.tap(find.text('Tentar novamente'));
      await tester.pumpAndSettle();
      expect(notifier.downloadCalls, 1);
    });
  });

  group('AppUpdateSettingsCard', () {
    testWidgets(
      'exibe versão, switch, última verificação e botões no Android',
      (tester) async {
        final notifier = await _pumpWithState(
          tester,
          AppUpdateState(
            isSupported: true,
            status: AppUpdateStatus.available,
            installedVersion: _installed,
            availableRelease: _sampleRelease,
            autoCheckEnabled: true,
            lastCheckedAt: DateTime(2026, 12, 5, 16, 30),
          ),
          const Padding(
            padding: EdgeInsets.all(16),
            child: AppUpdateSettingsCard(),
          ),
        );

        expect(find.text('Atualização do aplicativo'), findsOneWidget);
        expect(find.text('v1.0.0 (build 1000000)'), findsOneWidget);
        expect(find.text('Disponível: v1.2.0'), findsOneWidget);
        expect(find.text('Verificar agora'), findsOneWidget);
        expect(find.text('Atualizar'), findsOneWidget);

        await tester.tap(find.byType(Switch));
        await tester.pumpAndSettle();
        expect(notifier.lastAutoCheck, isFalse);

        await tester.tap(find.text('Verificar agora'));
        await tester.pumpAndSettle();
        expect(notifier.checkCalls, 1);
      },
    );

    testWidgets('exibe selo genérico Erro na atualização quando há erro', (
      tester,
    ) async {
      await _pumpWithState(
        tester,
        const AppUpdateState(
          isSupported: true,
          status: AppUpdateStatus.error,
          installedVersion: _installed,
          errorMessage: 'Falha ao verificar SHA-256.',
        ),
        const Padding(
          padding: EdgeInsets.all(16),
          child: AppUpdateSettingsCard(),
        ),
      );

      expect(find.text('Erro na atualização'), findsOneWidget);
      expect(find.text('Erro na verificação'), findsNothing);
      expect(find.text('Falha ao verificar SHA-256.'), findsOneWidget);
    });

    testWidgets('fica oculto quando não suportado (Web)', (tester) async {
      await _pumpWithState(
        tester,
        const AppUpdateState(isSupported: false),
        const AppUpdateSettingsCard(),
      );

      expect(find.text('Atualização do aplicativo'), findsNothing);
    });
  });

  group('ShellNavigationDrawer versão dinâmica', () {
    testWidgets('usa appVersionLabel quando informado e mantém fallback v1.0', (
      tester,
    ) async {
      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          home: Scaffold(
            body: ShellNavigationDrawer(
              sections: const <NavSection>[],
              currentPath: '/',
              expandedGroups: const <String>{},
              onToggleGroup: (_) {},
              onNavigate: (_) {},
              onAction: (_) {},
              onCustomizeMenu: () {},
              appVersionLabel: 'v1.2.3',
            ),
          ),
        ),
      );
      expect(find.text('Monitor de Rede v1.2.3'), findsOneWidget);

      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          home: Scaffold(
            body: ShellNavigationDrawer(
              sections: const <NavSection>[],
              currentPath: '/',
              expandedGroups: const <String>{},
              onToggleGroup: (_) {},
              onNavigate: (_) {},
              onAction: (_) {},
              onCustomizeMenu: () {},
            ),
          ),
        ),
      );
      expect(find.text('Monitor de Rede v1.0'), findsOneWidget);
    });
  });
}
