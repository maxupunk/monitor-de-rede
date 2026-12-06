import 'dart:async';
import 'dart:convert';

import 'package:dio/dio.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/update/app_update_models.dart';
import 'package:netmonitor_app/core/update/app_update_platform.dart';
import 'package:netmonitor_app/core/update/app_update_platform_io.dart';
import 'package:netmonitor_app/core/update/app_update_provider.dart';
import 'package:netmonitor_app/core/update/app_update_service.dart';
import 'package:shared_preferences/shared_preferences.dart';

const String _validSha256 =
    'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
const String _otherSha256 =
    'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';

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

  int getInstalledVersionCalls = 0;
  Completer<void>? getInstalledVersionGate;
  Completer<void>? verifyGate;
  final List<String> deletedStaleDirs = <String>[];
  final List<String> deletedFiles = <String>[];
  final List<String> verifiedPaths = <String>[];
  final List<String> verifiedHashes = <String>[];
  final List<(String, String)> renames = <(String, String)>[];
  final List<String> installedPaths = <String>[];
  final Set<String> existingFiles = <String>{};
  int openedUnknownSourcesCount = 0;

  @override
  bool get isSupported => supported;

  @override
  Future<InstalledAppVersion?> getInstalledVersion() async {
    getInstalledVersionCalls++;
    if (getInstalledVersionGate != null) {
      await getInstalledVersionGate!.future;
    }
    return installed;
  }

  @override
  Future<String?> getUpdatesDir() async => '/cache/apk_updates';

  @override
  Future<bool> verifySha256(String filePath, String expectedSha256) async {
    verifiedPaths.add(filePath);
    verifiedHashes.add(expectedSha256);
    if (verifyGate != null) {
      await verifyGate!.future;
    }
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
  Future<void> renameFile(String fromPath, String toPath) async {
    renames.add((fromPath, toPath));
    existingFiles.remove(fromPath);
    existingFiles.add(toPath);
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
  final List<RequestOptions> seenRequests = <RequestOptions>[];

  @override
  Future<ResponseBody> fetch(
    RequestOptions options,
    Stream<Uint8List>? requestStream,
    Future<void>? cancelFuture,
  ) {
    requests++;
    seenRequests.add(options);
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
  TestWidgetsFlutterBinding.ensureInitialized();

  setUp(() {
    SharedPreferences.setMockInitialValues(<String, Object>{});
  });

  group('AppUpdateService', () {
    test(
      'detecta atualização mais nova, envia headers apenas no /releases/latest e trata 404',
      () async {
        final platform = _FakePlatform();
        var statusCode = 200;
        final adapter = _StubAdapter((options) async {
          if (statusCode == 404) {
            return _jsonResponse(<String, dynamic>{
              'message': 'Not Found',
            }, statusCode: 404);
          }
          return _jsonResponse(
            _releaseJson(tag: 'v1.2.0', digest: 'sha256:$_validSha256'),
          );
        });
        final dio = Dio(
          BaseOptions(
            headers: const <String, Object?>{
              'User-Agent': 'NetMonitor-Android',
            },
          ),
        )..httpClientAdapter = adapter;

        final service = AppUpdateService(platform: platform, dio: dio);
        final found = await service.checkForUpdate();
        expect(found.hasUpdate, isTrue);
        expect(found.latestRelease?.tagName, 'v1.2.0');
        expect(
          adapter.seenRequests.first.headers['Accept'],
          'application/vnd.github+json',
        );
        expect(
          adapter.seenRequests.first.headers['X-GitHub-Api-Version'],
          '2022-11-28',
        );
        expect(
          adapter.seenRequests.first.headers['User-Agent'],
          'NetMonitor-Android',
        );

        statusCode = 404;
        final none = await service.checkForUpdate();
        expect(none.hasUpdate, isFalse);
        expect(none.latestRelease, isNull);
      },
    );

    test(
      'baixa de forma atômica em .part, valida SHA-256 em .part e renomeia para .apk (limpando .part em falha)',
      () async {
        final platform = _FakePlatform(sha256Result: true);
        final adapter = _StubAdapter((options) async {
          if (options.uri.path.endsWith('.sha256')) {
            return ResponseBody.fromString(
              '$_validSha256  netmonitor-v1.2.0.apk\n',
              200,
            );
          }
          return _jsonResponse(_releaseJson(tag: 'v1.2.0'));
        });
        final dio = Dio()..httpClientAdapter = adapter;

        final progressCalls = <int>[];
        final downloadedSavePaths = <String>[];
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
                downloadedSavePaths.add(savePath);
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

        const partPath = '/cache/apk_updates/netmonitor-v1.2.0.apk.part';
        const finalPath = '/cache/apk_updates/netmonitor-v1.2.0.apk';

        expect(path, finalPath);
        expect(downloadedSavePaths, <String>[partPath]);
        expect(platform.deletedStaleDirs, <String>['/cache/apk_updates']);
        expect(progressCalls, <int>[1024, 2048]);
        expect(verifyingCalled, isTrue);
        expect(platform.verifiedPaths, <String>[partPath]);
        expect(platform.verifiedHashes, <String>[_validSha256]);
        expect(platform.renames, <(String, String)>[(partPath, finalPath)]);

        // Headers da API GitHub não vazam para o download do .sha256.
        final shaReq = adapter.seenRequests.last;
        expect(shaReq.headers['Accept'], 'text/plain, */*');
        expect(shaReq.headers.containsKey('X-GitHub-Api-Version'), isFalse);

        // Em mismatch de SHA-256: .part é removido e não renomeia para .apk.
        platform.existingFiles.clear();
        platform.renames.clear();
        platform.deletedFiles.clear();
        platform.sha256Result = false;
        await expectLater(
          () => service.downloadAndVerifyApk(
            release,
            onProgress: (received, total) {},
          ),
          throwsA(isA<AppUpdateException>()),
        );
        expect(platform.deletedFiles, contains(partPath));
        expect(platform.renames, isEmpty);
        expect(platform.existingFiles.contains(finalPath), isFalse);
      },
    );

    test(
      'falha com AppUpdateException se o arquivo .sha256 anunciado retornar 404 ou conteúdo inválido',
      () async {
        final platform = _FakePlatform();
        var shaResponseStatus = 404;
        var shaResponseBody = 'not found';
        final dio = Dio()
          ..httpClientAdapter = _StubAdapter((options) async {
            if (options.uri.path.endsWith('.sha256')) {
              return ResponseBody.fromString(
                shaResponseBody,
                shaResponseStatus,
              );
            }
            return _jsonResponse(_releaseJson(tag: 'v1.2.0'));
          });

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
              },
        );

        final release = (await service.checkForUpdate()).latestRelease!;

        // 404 no .sha256 não pode pular verificação silenciosamente.
        await expectLater(
          () => service.downloadAndVerifyApk(
            release,
            onProgress: (received, total) {},
          ),
          throwsA(isA<AppUpdateException>()),
        );
        expect(
          platform.deletedFiles,
          contains('/cache/apk_updates/netmonitor-v1.2.0.apk.part'),
        );
        expect(platform.renames, isEmpty);

        // Conteúdo inválido no .sha256 também deve falhar e apagar .part.
        shaResponseStatus = 200;
        shaResponseBody = 'corrupted-content-without-hash';
        await expectLater(
          () => service.downloadAndVerifyApk(
            release,
            onProgress: (received, total) {},
          ),
          throwsA(isA<AppUpdateException>()),
        );
        expect(platform.renames, isEmpty);
      },
    );
  });

  group('AndroidAppUpdatePlatform', () {
    test(
      'converte PlatformException em AppUpdateException sem vazar formato cru',
      () async {
        const channel = MethodChannel('com.netmonitor.app/updater_test');
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
            .setMockMethodCallHandler(channel, (call) async {
              throw PlatformException(
                code: 'INSTALLER_UNAVAILABLE',
                message: 'Nenhum instalador de pacotes encontrado.',
              );
            });
        addTearDown(
          () => TestDefaultBinaryMessengerBinding
              .instance
              .defaultBinaryMessenger
              .setMockMethodCallHandler(channel, null),
        );

        const platform = AndroidAppUpdatePlatform(
          channel: channel,
          isSupportedOverride: true,
        );

        await expectLater(
          () => platform.installApk('/cache/apk_updates/app.apk'),
          throwsA(
            isA<AppUpdateException>().having(
              (e) => e.message,
              'message',
              'Nenhum instalador de pacotes encontrado.',
            ),
          ),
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
      'deduplica chamadas concorrentes em ensureLoaded, checkForUpdates e startDownloadAndInstall',
      () async {
        final platform = _FakePlatform();
        platform.getInstalledVersionGate = Completer<void>();

        final checkGate = Completer<void>();
        final adapter = _StubAdapter((_) async {
          await checkGate.future;
          return _jsonResponse(
            _releaseJson(tag: 'v1.2.0', digest: 'sha256:$_validSha256'),
          );
        });
        final dio = Dio()..httpClientAdapter = adapter;

        var downloadsStarted = 0;
        final downloadGate = Completer<void>();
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
                downloadsStarted++;
                platform.existingFiles.add(savePath);
                await downloadGate.future;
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

        // Duas chamadas concorrentes de ensureLoaded -> apenas 1 getInstalledVersion.
        final fLoad1 = notifier.ensureLoaded();
        final fLoad2 = notifier.ensureLoaded();
        platform.getInstalledVersionGate!.complete();
        await Future.wait<void>(<Future<void>>[fLoad1, fLoad2]);
        expect(platform.getInstalledVersionCalls, 1);

        // Duas chamadas concorrentes de checkForUpdates -> apenas 1 request HTTP.
        final fCheck1 = notifier.checkForUpdates(manual: true);
        final fCheck2 = notifier.checkForUpdates(manual: true);
        checkGate.complete();
        await Future.wait<void>(<Future<void>>[fCheck1, fCheck2]);
        expect(adapter.requests, 1);

        // Duas chamadas concorrentes de startDownloadAndInstall -> apenas 1 download.
        final fDl1 = notifier.startDownloadAndInstall();
        final fDl2 = notifier.startDownloadAndInstall();
        downloadGate.complete();
        await Future.wait<void>(<Future<void>>[fDl1, fDl2]);
        expect(downloadsStarted, 1);
      },
    );

    test(
      'invalida cache quando SHA-256 da release muda e rebaixa APK corrompido em cache',
      () async {
        final platform = _FakePlatform();
        var currentDigest = _validSha256;
        final dio = Dio()
          ..httpClientAdapter = _StubAdapter(
            (_) async => _jsonResponse(
              _releaseJson(tag: 'v1.2.0', digest: 'sha256:$currentDigest'),
            ),
          );

        var downloads = 0;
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
                downloads++;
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
        expect(downloads, 1);
        expect(
          container.read(appUpdateProvider).downloadedFilePath,
          '/cache/apk_updates/netmonitor-v1.2.0.apk',
        );

        // Se a mesma tag foi republicada com outro digest, o cache é descartado.
        currentDigest = _otherSha256;
        await notifier.checkForUpdates(manual: true);
        expect(container.read(appUpdateProvider).downloadedFilePath, isNull);

        // Baixa novamente; agora corrompe o cache e chama installDownloadedApk:
        // deve apagar o arquivo corrompido e baixar de novo.
        await notifier.startDownloadAndInstall();
        expect(downloads, 2);

        var verifyCall = 0;
        platform.sha256Result = false;
        // Na primeira verificação (cache) falha; na segunda (após redownload) passa.
        final originalVerify = platform.verifySha256;
        final redownloadPlatform = _ConditionalVerifyPlatform(
          onVerify: (_) {
            verifyCall++;
            return verifyCall > 1;
          },
        );
        final redownloadContainer = ProviderContainer(
          overrides: <Override>[
            appUpdatePlatformProvider.overrideWithValue(redownloadPlatform),
            appUpdateServiceProvider.overrideWithValue(
              AppUpdateService(
                platform: redownloadPlatform,
                dio: dio,
                downloader:
                    ({
                      required url,
                      required savePath,
                      required onProgress,
                      cancelToken,
                    }) async {
                      downloads++;
                      redownloadPlatform.existingFiles.add(savePath);
                    },
              ),
            ),
          ],
        );
        addTearDown(redownloadContainer.dispose);
        expect(originalVerify, isNotNull);

        final n2 = redownloadContainer.read(appUpdateProvider.notifier);
        await n2.checkForUpdates(manual: true);
        // Simula APK já em cache sem baixar antes.
        redownloadPlatform.existingFiles.add(
          '/cache/apk_updates/netmonitor-v1.2.0.apk',
        );
        n2.state = n2.state.copyWith(
          status: AppUpdateStatus.readyToInstall,
          downloadedFilePath: '/cache/apk_updates/netmonitor-v1.2.0.apk',
        );
        final beforeDownloads = downloads;
        await n2.installDownloadedApk();
        expect(downloads, beforeDownloads + 1);
        expect(
          redownloadContainer.read(appUpdateProvider).status,
          AppUpdateStatus.readyToInstall,
        );
      },
    );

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

        await notifier.initializeAndCheckIfNeeded();
        expect(adapter.requests, 1);
        expect(
          container.read(appUpdateProvider).status,
          AppUpdateStatus.available,
        );

        now = now.add(const Duration(hours: 2));
        await notifier.onAppResumed();
        expect(adapter.requests, 1);

        await notifier.dismissBanner();
        expect(container.read(appUpdateProvider).shouldShowBanner, isFalse);

        await notifier.checkForUpdates(manual: true);
        expect(adapter.requests, 2);
        expect(container.read(appUpdateProvider).shouldShowBanner, isTrue);

        now = now.add(const Duration(hours: 6));
        await notifier.onAppResumed();
        expect(adapter.requests, 3);
      },
    );

    test(
      'fluxo awaitingPermission -> onAppResumed() -> installApk e preservação de readyToInstall',
      () async {
        var now = DateTime(2026, 12, 5, 10, 0);
        final platform = _FakePlatform(canInstall: false);
        final adapter = _StubAdapter(
          (_) async => _jsonResponse(
            _releaseJson(tag: 'v1.3.0', digest: 'sha256:$_validSha256'),
          ),
        );
        final dio = Dio()..httpClientAdapter = adapter;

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
            appUpdateClockProvider.overrideWithValue(() => now),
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

        // Mesmo após 8 horas, onAppResumed não deve sobrescrever readyToInstall.
        final requestsBefore = adapter.requests;
        now = now.add(const Duration(hours: 8));
        await notifier.onAppResumed();
        expect(
          container.read(appUpdateProvider).status,
          AppUpdateStatus.readyToInstall,
        );
        expect(adapter.requests, requestsBefore);
      },
    );

    test(
      'cancelDownload durante verifying mantém available sem sobrescrever com error',
      () async {
        final platform = _FakePlatform();
        platform.verifyGate = Completer<void>();

        final dio = Dio()
          ..httpClientAdapter = _StubAdapter(
            (_) async => _jsonResponse(
              _releaseJson(tag: 'v1.4.0', digest: 'sha256:$_validSha256'),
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

        final future = notifier.startDownloadAndInstall();
        // Aguarda entrar no passo verifying.
        await Future<void>.delayed(Duration.zero);
        await Future<void>.delayed(Duration.zero);
        expect(
          container.read(appUpdateProvider).status,
          AppUpdateStatus.verifying,
        );

        notifier.cancelDownload();
        platform.sha256Result = false;
        platform.verifyGate!.complete();
        await future;

        final state = container.read(appUpdateProvider);
        expect(state.status, AppUpdateStatus.available);
        expect(state.errorMessage, isNull);
      },
    );

    test(
      'descarte do container durante operação assíncrona não lança StateError',
      () async {
        final platform = _FakePlatform();
        final checkGate = Completer<void>();
        final dio = Dio()
          ..httpClientAdapter = _StubAdapter((_) async {
            await checkGate.future;
            return _jsonResponse(
              _releaseJson(tag: 'v1.5.0', digest: 'sha256:$_validSha256'),
            );
          });

        final container = ProviderContainer(
          overrides: <Override>[
            appUpdatePlatformProvider.overrideWithValue(platform),
            appUpdateServiceProvider.overrideWithValue(
              AppUpdateService(platform: platform, dio: dio),
            ),
          ],
        );

        final future = container
            .read(appUpdateProvider.notifier)
            .checkForUpdates(manual: true);
        container.dispose();
        checkGate.complete();
        await expectLater(future, completes);
      },
    );
  });
}

class _ConditionalVerifyPlatform extends _FakePlatform {
  _ConditionalVerifyPlatform({required this.onVerify});

  final bool Function(String filePath) onVerify;

  @override
  Future<bool> verifySha256(String filePath, String expectedSha256) async {
    verifiedPaths.add(filePath);
    verifiedHashes.add(expectedSha256);
    return onVerify(filePath);
  }
}
