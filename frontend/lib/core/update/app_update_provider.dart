import 'package:dio/dio.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/update/app_update_models.dart';
import 'package:netmonitor_app/core/update/app_update_platform.dart';
import 'package:netmonitor_app/core/update/app_update_service.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:shared_preferences/shared_preferences.dart';

/// Intervalo mínimo entre verificações silenciosas (sem polling / sem timer).
const Duration appUpdateAutoCheckCooldown = Duration(hours: 6);

const String _kAutoCheckEnabledKey = 'app_update_auto_check_enabled';
const String _kLastCheckedAtKey = 'app_update_last_checked_at';
const String _kDismissedTagKey = 'app_update_dismissed_tag';

/// Relógio injetável para testes determinísticos de cooldown (AGENTS.md §10).
final appUpdateClockProvider = Provider<DateTime Function()>(
  (_) => DateTime.now,
);

/// Implementação de plataforma para o atualizador Android (stub na Web).
final appUpdatePlatformProvider = Provider<AppUpdatePlatform>(
  (_) => createAppUpdatePlatform(),
);

/// Serviço HTTP/download dedicado de atualizações via GitHub Releases.
final appUpdateServiceProvider = Provider<AppUpdateService>((ref) {
  final service = AppUpdateService(
    platform: ref.watch(appUpdatePlatformProvider),
  );
  ref.onDispose(service.close);
  return service;
});

/// Gerencia verificação, download, permissão e instalação de APK no Android.
class AppUpdateNotifier extends Notifier<AppUpdateState> {
  bool _prefsLoaded = false;
  bool _disposed = false;
  bool _checking = false;
  bool _downloading = false;
  bool _installing = false;
  Future<void>? _loadFuture;
  CancelToken? _downloadCancelToken;

  AppUpdatePlatform get _platform => ref.read(appUpdatePlatformProvider);
  AppUpdateService get _service => ref.read(appUpdateServiceProvider);
  DateTime Function() get _now => ref.read(appUpdateClockProvider);

  @override
  AppUpdateState build() {
    final platform = ref.watch(appUpdatePlatformProvider);
    _prefsLoaded = false;
    _disposed = false;
    _checking = false;
    _downloading = false;
    _installing = false;
    _loadFuture = null;
    ref.onDispose(() {
      _disposed = true;
      _downloadCancelToken?.cancel('disposed');
      _downloadCancelToken = null;
    });
    return AppUpdateState(isSupported: platform.isSupported);
  }

  void _setState(AppUpdateState next) {
    if (_disposed) return;
    state = next;
  }

  static bool _isSameApkAsset(AppUpdateRelease a, AppUpdateRelease b) {
    return a.tagName == b.tagName &&
        a.apkDownloadUrl == b.apkDownloadUrl &&
        a.sha256 == b.sha256 &&
        a.sha256AssetUrl == b.sha256AssetUrl &&
        a.apkSizeBytes == b.apkSizeBytes;
  }

  /// Carrega preferências salvas e a versão instalada sem disparar rede,
  /// deduplicando chamadas concorrentes (ex.: shell + tela de configurações).
  Future<void> ensureLoaded() {
    if (_disposed || !state.isSupported) return Future<void>.value();
    final inflight = _loadFuture;
    if (inflight != null) return inflight;

    final future = _runEnsureLoaded();
    _loadFuture = future;
    future.whenComplete(() {
      if (identical(_loadFuture, future)) {
        _loadFuture = null;
      }
    });
    return future;
  }

  Future<void> _runEnsureLoaded() async {
    if (_disposed || !state.isSupported) return;
    if (!_prefsLoaded) {
      final prefs = await SharedPreferences.getInstance();
      if (_disposed) return;
      final autoEnabled = prefs.getBool(_kAutoCheckEnabledKey) ?? true;
      final lastCheckedMs = prefs.getInt(_kLastCheckedAtKey);
      final dismissedTag = prefs.getString(_kDismissedTagKey);
      final installed = await _safeInstalledVersion();
      if (_disposed) return;
      _prefsLoaded = true;
      _setState(
        state.copyWith(
          autoCheckEnabled: autoEnabled,
          lastCheckedAt: lastCheckedMs != null
              ? DateTime.fromMillisecondsSinceEpoch(lastCheckedMs)
              : null,
          dismissedTag: dismissedTag,
          installedVersion: installed,
        ),
      );
      return;
    }

    if (state.installedVersion == null) {
      final installed = await _safeInstalledVersion();
      if (_disposed) return;
      if (installed != null) {
        _setState(state.copyWith(installedVersion: installed));
      }
    }
  }

  Future<InstalledAppVersion?> _safeInstalledVersion() async {
    try {
      return await _platform.getInstalledVersion();
    } catch (_) {
      return null;
    }
  }

  /// Inicializa preferências/versão e executa verificação silenciosa respeitando
  /// o cooldown de 6 horas quando `autoCheckEnabled` estiver ativo.
  Future<void> initializeAndCheckIfNeeded() async {
    if (_disposed || !state.isSupported) return;
    await ensureLoaded();
    if (_disposed || !state.autoCheckEnabled) return;
    if (_checking || _downloading || _installing || state.isBusy) return;

    final lastChecked = state.lastCheckedAt;
    final currentTime = _now();
    if (lastChecked != null &&
        currentTime.difference(lastChecked) < appUpdateAutoCheckCooldown) {
      return;
    }

    await checkForUpdates(manual: false);
  }

  /// Executa verificação de atualização contra a GitHub Releases API.
  /// Quando `manual == true`, ignora o cooldown e exibe erros ao usuário.
  Future<void> checkForUpdates({bool manual = true}) async {
    if (_disposed ||
        !state.isSupported ||
        _checking ||
        _downloading ||
        _installing ||
        state.isBusy) {
      return;
    }
    _checking = true;
    try {
      await ensureLoaded();
      if (_disposed) return;

      final previousRelease = state.availableRelease;
      final previousPath = state.downloadedFilePath;
      _setState(
        state.copyWith(
          status: AppUpdateStatus.checking,
          clearErrorMessage: true,
        ),
      );

      final result = await _service.checkForUpdate();
      if (_disposed) return;

      final checkedAt = _now();
      final prefs = await SharedPreferences.getInstance();
      if (_disposed) return;
      await prefs.setInt(_kLastCheckedAtKey, checkedAt.millisecondsSinceEpoch);
      if (_disposed) return;

      if (result.hasUpdate && result.latestRelease != null) {
        final release = result.latestRelease!;
        final sameAsset =
            previousRelease != null &&
            _isSameApkAsset(previousRelease, release);
        var clearDismissed = false;
        if (manual && state.dismissedTag == release.tagName) {
          await prefs.remove(_kDismissedTagKey);
          if (_disposed) return;
          clearDismissed = true;
        }
        _setState(
          state.copyWith(
            status: AppUpdateStatus.available,
            installedVersion: result.installedVersion,
            availableRelease: release,
            lastCheckedAt: checkedAt,
            clearDismissedTag: clearDismissed,
            clearDownloadedFilePath: !sameAsset,
            downloadedFilePath: sameAsset ? previousPath : null,
            receivedBytes: 0,
            totalBytes: release.apkSizeBytes,
            clearErrorMessage: true,
          ),
        );
      } else {
        _setState(
          state.copyWith(
            status: AppUpdateStatus.upToDate,
            installedVersion: result.installedVersion,
            clearAvailableRelease: true,
            clearDownloadedFilePath: true,
            lastCheckedAt: checkedAt,
            receivedBytes: 0,
            clearTotalBytes: true,
            clearErrorMessage: true,
          ),
        );
      }
    } catch (err) {
      if (_disposed) return;
      if (manual) {
        _setState(
          state.copyWith(
            status: AppUpdateStatus.error,
            errorMessage: describeError(
              err,
              fallback: 'Não foi possível verificar atualizações.',
            ),
          ),
        );
      } else {
        _setState(
          state.copyWith(
            status: state.availableRelease != null
                ? AppUpdateStatus.available
                : AppUpdateStatus.idle,
            clearErrorMessage: true,
          ),
        );
      }
    } finally {
      _checking = false;
    }
  }

  /// Ativa ou desativa a verificação automática silenciosa ao abrir o app.
  Future<void> setAutoCheckEnabled(bool enabled) async {
    if (_disposed || !state.isSupported) return;
    _setState(state.copyWith(autoCheckEnabled: enabled));
    final prefs = await SharedPreferences.getInstance();
    if (_disposed) return;
    await prefs.setBool(_kAutoCheckEnabledKey, enabled);
  }

  /// Oculta o banner para a tag atual até que uma versão mais nova seja lançada.
  Future<void> dismissBanner() async {
    if (_disposed) return;
    final tag = state.availableRelease?.tagName;
    if (tag == null) return;
    _setState(state.copyWith(dismissedTag: tag));
    final prefs = await SharedPreferences.getInstance();
    if (_disposed) return;
    await prefs.setString(_kDismissedTagKey, tag);
  }

  /// Revalida existência e SHA-256 de um APK já presente em cache.
  /// Apaga o arquivo local se o hash divergir.
  Future<bool> _verifyCachedApk(
    String filePath,
    AppUpdateRelease release, {
    CancelToken? cancelToken,
  }) async {
    if (!await _platform.fileExists(filePath)) return false;
    if (_disposed || (cancelToken?.isCancelled ?? false)) return false;
    if (!release.hasChecksumSource) return true;

    _setState(
      state.copyWith(
        status: AppUpdateStatus.verifying,
        clearErrorMessage: true,
      ),
    );

    final valid = await _service.verifyApkIntegrity(
      filePath,
      release,
      cancelToken: cancelToken,
    );
    if (_disposed || (cancelToken?.isCancelled ?? false)) return false;
    if (!valid) {
      await _platform.deleteFileIfExists(filePath);
      return false;
    }
    return true;
  }

  /// Baixa o APK da release disponível (ou reutiliza o cache após revalidar
  /// SHA-256) e inicia a instalação ou solicita a permissão do Android.
  Future<void> startDownloadAndInstall() async {
    if (_disposed ||
        !state.isSupported ||
        _checking ||
        _downloading ||
        _installing ||
        state.isBusy) {
      return;
    }
    final release = state.availableRelease;
    if (release == null) return;

    _downloading = true;
    final cancelToken = CancelToken();
    _downloadCancelToken = cancelToken;

    try {
      final existingPath = state.downloadedFilePath;
      if (existingPath != null) {
        final reusable = await _verifyCachedApk(
          existingPath,
          release,
          cancelToken: cancelToken,
        );
        if (_disposed || cancelToken.isCancelled) return;
        if (reusable) {
          await _proceedToInstallLocked(existingPath);
          return;
        }
        _setState(state.copyWith(clearDownloadedFilePath: true));
      }

      _setState(
        state.copyWith(
          status: AppUpdateStatus.downloading,
          receivedBytes: 0,
          totalBytes: release.apkSizeBytes,
          clearDownloadedFilePath: true,
          clearErrorMessage: true,
        ),
      );

      final path = await _service.downloadAndVerifyApk(
        release,
        cancelToken: cancelToken,
        onProgress: (received, total) {
          if (_disposed || cancelToken.isCancelled) return;
          _setState(
            state.copyWith(
              status: AppUpdateStatus.downloading,
              receivedBytes: received,
              totalBytes: total > 0 ? total : release.apkSizeBytes,
            ),
          );
        },
        onVerifying: () {
          if (_disposed || cancelToken.isCancelled) return;
          _setState(state.copyWith(status: AppUpdateStatus.verifying));
        },
      );

      if (_disposed || cancelToken.isCancelled) return;

      await _proceedToInstallLocked(path);
    } on DioException catch (err) {
      if (_disposed) return;
      if (cancelToken.isCancelled || CancelToken.isCancel(err)) {
        _setState(
          state.copyWith(
            status: state.availableRelease != null
                ? AppUpdateStatus.available
                : AppUpdateStatus.idle,
            receivedBytes: 0,
            clearErrorMessage: true,
          ),
        );
        return;
      }
      _setState(
        state.copyWith(
          status: AppUpdateStatus.error,
          errorMessage: describeError(
            err,
            fallback: 'Não foi possível baixar a atualização.',
          ),
        ),
      );
    } catch (err) {
      if (_disposed) return;
      if (cancelToken.isCancelled) {
        _setState(
          state.copyWith(
            status: state.availableRelease != null
                ? AppUpdateStatus.available
                : AppUpdateStatus.idle,
            receivedBytes: 0,
            clearErrorMessage: true,
          ),
        );
        return;
      }
      _setState(
        state.copyWith(
          status: AppUpdateStatus.error,
          errorMessage: describeError(
            err,
            fallback: 'Não foi possível baixar a atualização.',
          ),
        ),
      );
    } finally {
      if (identical(_downloadCancelToken, cancelToken)) {
        _downloadCancelToken = null;
      }
      _downloading = false;
    }
  }

  /// Cancela o download ou verificação em andamento e retorna a `available`.
  void cancelDownload() {
    if (_disposed) return;
    final token = _downloadCancelToken;
    _downloadCancelToken = null;
    if (token != null && !token.isCancelled) {
      token.cancel('user_cancelled');
    }
    if (state.status == AppUpdateStatus.downloading ||
        state.status == AppUpdateStatus.verifying) {
      _setState(
        state.copyWith(
          status: state.availableRelease != null
              ? AppUpdateStatus.available
              : AppUpdateStatus.idle,
          receivedBytes: 0,
          clearErrorMessage: true,
        ),
      );
    }
  }

  /// Abre as configurações do Android para permitir instalação de apps de
  /// fontes desconhecidas por este aplicativo.
  Future<void> openUnknownSourcesSettings() async {
    if (_disposed || !state.isSupported) return;
    try {
      await _platform.openUnknownSourcesSettings();
    } catch (err) {
      if (_disposed) return;
      _setState(
        state.copyWith(
          status: AppUpdateStatus.error,
          errorMessage: describeError(
            err,
            fallback: 'Não foi possível abrir as configurações do Android.',
          ),
        ),
      );
    }
  }

  /// Revalida o APK já baixado (existência + SHA-256) e abre o instalador.
  /// Se o arquivo tiver sido removido ou estiver corrompido, baixa novamente.
  Future<void> installDownloadedApk() async {
    if (_disposed ||
        !state.isSupported ||
        _checking ||
        _downloading ||
        _installing ||
        state.isBusy) {
      return;
    }
    final path = state.downloadedFilePath;
    final release = state.availableRelease;
    if (path == null || release == null) return;

    var needsRedownload = false;
    _installing = true;
    try {
      final reusable = await _verifyCachedApk(path, release);
      if (_disposed) return;
      if (!reusable) {
        _setState(
          state.copyWith(
            status: AppUpdateStatus.available,
            clearDownloadedFilePath: true,
          ),
        );
        needsRedownload = true;
      } else {
        await _proceedToInstallLocked(path);
      }
    } catch (err) {
      if (_disposed) return;
      _setState(
        state.copyWith(
          status: AppUpdateStatus.error,
          errorMessage: describeError(
            err,
            fallback: 'Não foi possível verificar ou instalar a atualização.',
          ),
        ),
      );
    } finally {
      _installing = false;
    }

    if (needsRedownload && !_disposed) {
      await startDownloadAndInstall();
    }
  }

  Future<void> _proceedToInstallLocked(String filePath) async {
    try {
      final allowed = await _platform.canRequestPackageInstalls();
      if (_disposed) return;
      if (!allowed) {
        _setState(
          state.copyWith(
            status: AppUpdateStatus.awaitingPermission,
            downloadedFilePath: filePath,
            clearErrorMessage: true,
          ),
        );
        return;
      }

      _setState(
        state.copyWith(
          status: AppUpdateStatus.readyToInstall,
          downloadedFilePath: filePath,
          clearErrorMessage: true,
        ),
      );

      final launched = await _platform.installApk(filePath);
      if (_disposed) return;
      if (!launched) {
        _setState(
          state.copyWith(
            status: AppUpdateStatus.error,
            downloadedFilePath: filePath,
            errorMessage: 'Não foi possível abrir o instalador do Android.',
          ),
        );
      }
    } catch (err) {
      if (_disposed) return;
      _setState(
        state.copyWith(
          status: AppUpdateStatus.error,
          downloadedFilePath: filePath,
          errorMessage: describeError(
            err,
            fallback: 'Não foi possível iniciar a instalação da atualização.',
          ),
        ),
      );
    }
  }

  /// Chamado quando o aplicativo retorna ao primeiro plano (`AppLifecycleState.resumed`).
  ///
  /// - Se estava aguardando permissão de fontes desconhecidas e o usuário a
  ///   concedeu, revalida o cache e prossegue automaticamente para a instalação.
  /// - Se já está pronto para instalar (`readyToInstall`) ou ocupado, preserva
  ///   o estado atual sem rebaixá-lo com uma nova consulta silenciosa.
  /// - Caso contrário, executa a verificação silenciosa protegida por cooldown.
  Future<void> onAppResumed() async {
    if (_disposed || !state.isSupported) return;
    if (state.status == AppUpdateStatus.awaitingPermission &&
        state.downloadedFilePath != null) {
      if (_installing || _downloading) return;
      final path = state.downloadedFilePath!;
      final release = state.availableRelease;
      _installing = true;
      try {
        final allowed = await _platform.canRequestPackageInstalls();
        if (_disposed || !allowed) return;
        final exists = await _platform.fileExists(path);
        if (_disposed) return;
        if (!exists) {
          _setState(
            state.copyWith(
              status: AppUpdateStatus.available,
              clearDownloadedFilePath: true,
            ),
          );
          return;
        }
        if (release != null && release.sha256 != null) {
          final valid = await _platform.verifySha256(path, release.sha256!);
          if (_disposed) return;
          if (!valid) {
            await _platform.deleteFileIfExists(path);
            if (_disposed) return;
            _setState(
              state.copyWith(
                status: AppUpdateStatus.available,
                clearDownloadedFilePath: true,
              ),
            );
            return;
          }
        }
        await _proceedToInstallLocked(path);
      } catch (_) {
        // Mantém o estado awaitingPermission para o usuário tentar novamente.
      } finally {
        _installing = false;
      }
      return;
    }

    if (state.status == AppUpdateStatus.readyToInstall ||
        _checking ||
        _downloading ||
        _installing ||
        state.isBusy) {
      return;
    }
    await initializeAndCheckIfNeeded();
  }
}

final appUpdateProvider = NotifierProvider<AppUpdateNotifier, AppUpdateState>(
  AppUpdateNotifier.new,
);
