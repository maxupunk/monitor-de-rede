import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:dio/dio.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/update/app_update_models.dart';
import 'package:netmonitor_app/core/update/app_update_platform.dart';
import 'package:netmonitor_app/core/update/app_update_provider.dart';
import 'package:netmonitor_app/core/update/app_update_service.dart';
import 'package:shared_preferences/shared_preferences.dart';

const String _validSha256 =
    'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';

class _FakePlatform extends AppUpdatePlatform {
  _FakePlatform({
    this.supported = true,
    this.canInstall = true,
    this.sha256Result = true,
  });

  final bool supported;
  InstalledAppVersion? installed = const InstalledAppVersion(
    versionName: '1.0.0',
    versionCode: 1000000,
  );
  bool canInstall;
  bool sha256Result;
  bool installResult = true;

  final List<String> deletedStaleDirs = <String>[];
  final List<String> deletedFiles = <String>[];
  final List<String> verifiedHashes = <String>[];
  final List<String> installedPaths = <String>[];
  final Set<String> existingFiles = <String>{};
  int openedUnknownSourcesCount = 0;

  @override
  bool get isSupported => supported;

  @override
  Future<InstalledAppVersion?> getInstalledVersion() async => installed;

  @override
  Future<String?> getUpdatesDir() async => '/cache/apk_updates';

  @override
  Future<bool> verifySha256(String filePath, String expectedSha256) async {
    verifiedHashes.add(expectedSha256);
    return sha256Result;
  }

  @override
  Future<bool> canRequestPackageInstalls() async => canInstall;

  @override
  Future<bool> openUnknownSourcesSettings() async {
    openedUnknownSourcesCount++;
    return true;
  }

  @override
  Future<bool> installApk(String filePath) async {
    installedPaths.add(filePath);
    return installResult;
  }

  @override
  Future<void> deleteStaleApks(
    String updatesDir, {
    String? keepFilePath,
  }) async {
    deletedStaleDirs.add(updatesDir);
  }

  @override
  Future<void> deleteFileIfExists(String filePath) async {
    deletedFiles.add(filePath);
    existingFiles.remove(filePath);
  }

  @override
  Future<bool> fileExists(String filePath) async =>
      existingFiles.contains(filePath);

  @override
  String joinPath(String dir, String fileName) => '$dir/$fileName';
}

class _StubAdapter implements HttpClientAdapter {
  _StubAdapter(this._handler);

  final Future<ResponseBody> Function(RequestOptions options) _handler;
  int requests = 0;

  @override
  Future<ResponseBody> fetch(
    RequestOptions options,
    Stream<Uint8List>? requestStream,
    Future<void>? cancelFuture,
  ) {
    requests++;
    return _handler(options);
  }

  @override
  void close({bool force = false}) {}
}

ResponseBody _jsonResponse(Map<String, dynamic> body, {int statusCode = 200}) {
  return ResponseBody.fromString(
    jsonEncode(body),
    statusCode,
    headers: <String, List<String>>{
      Headers.contentTypeHeader: <String>['application/json; charset=utf-8'],
    },
  );
}

Map<String, dynamic> _releaseJson({
  String tag = 'v1.2.0',
  String? digest,
  bool includeSha256Asset = true,
}) {
  return <String, dynamic>{
    'tag_name': tag,
    'name': 'NetMonitor $tag',
    'body': 'Correções e melhorias.',
    'html_url': 'https://github.com/maxupunk/monitor-de-rede/releases/tag/$tag',
    'assets': <Map<String, dynamic>>[
      <String, dynamic>{
        'name': 'netmonitor-$tag.apk',
        'size': 2048,
        'digest': ?digest,
        'browser_download_url':
            'https://downloads.example.test/netmonitor-$tag.apk',
      },
      if (includeSha256Asset)
        <String, dynamic>{
          'name': 'netmonitor-$tag.apk.sha256',
          'size': 90,
          'browser_download_url':
              'https://downloads.example.test/netmonitor-$tag.apk.sha256',
        },
    ],
  };
}

void main() {
  setUp(() {
    SharedPreferences.setMockInitialValues(<String, Object>{});
  });

  group('AppUpdateService', () {
    test('detecta atualização mais nova e trata 404 como atualizado', () async {
      final platform = _FakePlatform();
      var statusCode = 200;
      final dio = Dio()
        ..httpClientAdapter = _StubAdapter((options) async {
          if (statusCode == 404) {
            return _jsonResponse(<String, dynamic>{
              'message': 'Not Found',
            }, statusCode: 404);
          }
          return _jsonResponse(
            _releaseJson(tag: 'v1.2.0', digest: 'sha256:$_validSha256'),
          );
        });

      final service = AppUpdateService(platform: platform, dio: dio);
      final found = await service.checkForUpdate();
      expect(found.hasUpdate, isTrue);
      expect(found.latestRelease?.tagName, 'v1.2.0');

      statusCode = 404;
      final none = await service.checkForUpdate();
      expect(none.hasUpdate, isFalse);
      expect(none.latestRelease, isNull);
    });

    test(
      'baixa APK limpando antigos, resolve .sha256 e valida integridade (sucesso e falha)',
      () async {
        final platform = _FakePlatform(sha256Result: true);
        final dio = Dio()
          ..httpClientAdapter = _StubAdapter((options) async {
            if (options.uri.path.endsWith('.sha256')) {
              return ResponseBody.fromString(
                '$_validSha256  netmonitor-v1.2.0.apk\n',
                200,
              );
            }
            return _jsonResponse(_releaseJson(tag: 'v1.2.0'));
          });

        final progressCalls = <int>[];
        var verifyingCalled = false;

        final service = AppUpdateService(
          platform: platform,
          dio: dio,
          downloader:
              ({
                required url,
                required savePath,
                required onProgress,
                cancelToken,
              }) async {
                platform.existingFiles.add(savePath);
                onProgress(1024, 2048);
                onProgress(2048, 2048);
              },
        );

        final check = await service.checkForUpdate();
        final release = check.latestRelease!;

        final path = await service.downloadAndVerifyApk(
          release,
          onProgress: (received, total) => progressCalls.add(received),
          onVerifying: () => verifyingCalled = true,
        );

        expect(path, '/cache/apk_updates/netmonitor-v1.2.0.apk');
        expect(platform.deletedStaleDirs, <String>['/cache/apk_updates']);
        expect(progressCalls, <int>[1024, 2048]);
        expect(verifyingCalled, isTrue);
        expect(platform.verifiedHashes, <String>[_validSha256]);

        // Agora simula mismatch de SHA-256: arquivo deve ser removido e erro lançado.
        platform.sha256Result = false;
        await expectLater(
          () => service.downloadAndVerifyApk(
            release,
            onProgress: (received, total) {},
          ),
          throwsA(isA<AppUpdateException>()),
        );
        expect(
          platform.deletedFiles,
          contains('/cache/apk_updates/netmonitor-v1.2.0.apk'),
        );
      },
    );
  });

  group('AppUpdateNotifier', () {
    test('é no-op limpo quando a plataforma não é suportada (Web)', () async {
      final platform = _FakePlatform(supported: false);
      final adapter = _StubAdapter((_) async => _jsonResponse(_releaseJson()));
      final dio = Dio()..httpClientAdapter = adapter;

      final container = ProviderContainer(
        overrides: <Override>[
          appUpdatePlatformProvider.overrideWithValue(platform),
          appUpdateServiceProvider.overrideWithValue(
            AppUpdateService(platform: platform, dio: dio),
          ),
        ],
      );
      addTearDown(container.dispose);

      await container
          .read(appUpdateProvider.notifier)
          .initializeAndCheckIfNeeded();
      await container
          .read(appUpdateProvider.notifier)
          .checkForUpdates(manual: true);

      final state = container.read(appUpdateProvider);
      expect(state.isSupported, isFalse);
      expect(state.shouldShowBanner, isFalse);
      expect(adapter.requests, 0);
    });

    test(
      'respeita cooldown de 6 horas no auto-check, mas manual sempre verifica',
      () async {
        var now = DateTime(2026, 12, 5, 10, 0);
        final platform = _FakePlatform();
        final adapter = _StubAdapter(
          (_) async => _jsonResponse(
            _releaseJson(tag: 'v1.2.0', digest: 'sha256:$_validSha256'),
          ),
        );
        final dio = Dio()..httpClientAdapter = adapter;

        final container = ProviderContainer(
          overrides: <Override>[
            appUpdateClockProvider.overrideWithValue(() => now),
            appUpdatePlatformProvider.overrideWithValue(platform),
            appUpdateServiceProvider.overrideWithValue(
              AppUpdateService(platform: platform, dio: dio),
            ),
          ],
        );
        addTearDown(container.dispose);

        final notifier = container.read(appUpdateProvider.notifier);

        // Primeira abertura: consulta GitHub.
        await notifier.initializeAndCheckIfNeeded();
        expect(adapter.requests, 1);
        expect(
          container.read(appUpdateProvider).status,
          AppUpdateStatus.available,
        );

        // 2 horas depois: dentro do cooldown, não consulta de novo.
        now = now.add(const Duration(hours: 2));
        await notifier.onAppResumed();
        expect(adapter.requests, 1);

        // Dispensa o banner para v1.2.0.
        await notifier.dismissBanner();
        expect(container.read(appUpdateProvider).shouldShowBanner, isFalse);

        // Verificação manual ignora cooldown e limpa dismiss da mesma tag.
        await notifier.checkForUpdates(manual: true);
        expect(adapter.requests, 2);
        expect(container.read(appUpdateProvider).shouldShowBanner, isTrue);

        // 6 horas depois: cooldown vencido, volta a consultar automaticamente.
        now = now.add(const Duration(hours: 6));
        await notifier.onAppResumed();
        expect(adapter.requests, 3);
      },
    );

    test(
      'fluxo awaitingPermission -> onAppResumed() -> installApk automático',
      () async {
        final platform = _FakePlatform(canInstall: false);
        final dio = Dio()
          ..httpClientAdapter = _StubAdapter(
            (_) async => _jsonResponse(
              _releaseJson(tag: 'v1.3.0', digest: 'sha256:$_validSha256'),
            ),
          );

        final service = AppUpdateService(
          platform: platform,
          dio: dio,
          downloader:
              ({
                required url,
                required savePath,
                required onProgress,
                cancelToken,
              }) async {
                platform.existingFiles.add(savePath);
                onProgress(2048, 2048);
              },
        );

        final container = ProviderContainer(
          overrides: <Override>[
            appUpdatePlatformProvider.overrideWithValue(platform),
            appUpdateServiceProvider.overrideWithValue(service),
          ],
        );
        addTearDown(container.dispose);

        final notifier = container.read(appUpdateProvider.notifier);
        await notifier.checkForUpdates(manual: true);
        await notifier.startDownloadAndInstall();

        expect(
          container.read(appUpdateProvider).status,
          AppUpdateStatus.awaitingPermission,
        );
        expect(platform.installedPaths, isEmpty);

        // Usuário abre configurações e concede permissão antes de voltar ao app.
        await notifier.openUnknownSourcesSettings();
        expect(platform.openedUnknownSourcesCount, 1);

        platform.canInstall = true;
        await notifier.onAppResumed();

        expect(
          container.read(appUpdateProvider).status,
          AppUpdateStatus.readyToInstall,
        );
        expect(platform.installedPaths, <String>[
          '/cache/apk_updates/netmonitor-v1.3.0.apk',
        ]);
      },
    );

    test(
      'cancelDownload interrompe download e volta para available sem erro',
      () async {
        final platform = _FakePlatform();
        final dio = Dio()
          ..httpClientAdapter = _StubAdapter(
            (_) async => _jsonResponse(
              _releaseJson(tag: 'v1.4.0', digest: 'sha256:$_validSha256'),
            ),
          );

        final downloadStarted = Completer<void>();
        final service = AppUpdateService(
          platform: platform,
          dio: dio,
          downloader:
              ({
                required url,
                required savePath,
                required onProgress,
                cancelToken,
              }) async {
                onProgress(512, 2048);
                downloadStarted.complete();
                await cancelToken!.whenCancel;
                throw DioException.requestCancelled(
                  requestOptions: RequestOptions(path: url),
                  reason: 'cancelled',
                );
              },
        );

        final container = ProviderContainer(
          overrides: <Override>[
            appUpdatePlatformProvider.overrideWithValue(platform),
            appUpdateServiceProvider.overrideWithValue(service),
          ],
        );
        addTearDown(container.dispose);

        final notifier = container.read(appUpdateProvider.notifier);
        await notifier.checkForUpdates(manual: true);

        final future = notifier.startDownloadAndInstall();
        await downloadStarted.future;
        expect(
          container.read(appUpdateProvider).status,
          AppUpdateStatus.downloading,
        );

        notifier.cancelDownload();
        await future;

        final state = container.read(appUpdateProvider);
        expect(state.status, AppUpdateStatus.available);
        expect(state.errorMessage, isNull);
      },
    );
  });
}
