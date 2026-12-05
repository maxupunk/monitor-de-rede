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
final appUpdateServiceProvider = Provider<AppUpdateService>(
  (ref) => AppUpdateService(platform: ref.watch(appUpdatePlatformProvider)),
);

/// Gerencia verificação, download, permissão e instalação de APK no Android.
class AppUpdateNotifier extends Notifier<AppUpdateState> {
  bool _prefsLoaded = false;
  CancelToken? _downloadCancelToken;

  AppUpdatePlatform get _platform => ref.read(appUpdatePlatformProvider);
  AppUpdateService get _service => ref.read(appUpdateServiceProvider);
  DateTime Function() get _now => ref.read(appUpdateClockProvider);

  @override
  AppUpdateState build() {
    final platform = ref.watch(appUpdatePlatformProvider);
    _prefsLoaded = false;
    ref.onDispose(() {
      _downloadCancelToken?.cancel('disposed');
      _downloadCancelToken = null;
    });
    return AppUpdateState(isSupported: platform.isSupported);
  }

  /// Carrega preferências salvas e a versão instalada sem disparar rede.
  Future<void> ensureLoaded() async {
    if (!state.isSupported) return;
    if (!_prefsLoaded) {
      final prefs = await SharedPreferences.getInstance();
      final autoEnabled = prefs.getBool(_kAutoCheckEnabledKey) ?? true;
      final lastCheckedMs = prefs.getInt(_kLastCheckedAtKey);
      final dismissedTag = prefs.getString(_kDismissedTagKey);
      final installed = await _safeInstalledVersion();
      _prefsLoaded = true;
      state = state.copyWith(
        autoCheckEnabled: autoEnabled,
        lastCheckedAt: lastCheckedMs != null
            ? DateTime.fromMillisecondsSinceEpoch(lastCheckedMs)
            : null,
        dismissedTag: dismissedTag,
        installedVersion: installed,
      );
      return;
    }

    if (state.installedVersion == null) {
      final installed = await _safeInstalledVersion();
      if (installed != null) {
        state = state.copyWith(installedVersion: installed);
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
    if (!state.isSupported) return;
    await ensureLoaded();
    if (!state.autoCheckEnabled) return;
    if (state.isBusy) return;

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
    if (!state.isSupported || state.isBusy) return;
    await ensureLoaded();

    final previousRelease = state.availableRelease;
    final previousPath = state.downloadedFilePath;
    state = state.copyWith(
      status: AppUpdateStatus.checking,
      clearErrorMessage: true,
    );

    try {
      final result = await _service.checkForUpdate();
      final checkedAt = _now();
      final prefs = await SharedPreferences.getInstance();
      await prefs.setInt(_kLastCheckedAtKey, checkedAt.millisecondsSinceEpoch);

      if (result.hasUpdate && result.latestRelease != null) {
        final release = result.latestRelease!;
        final sameTag = previousRelease?.tagName == release.tagName;
        var clearDismissed = false;
        if (manual && state.dismissedTag == release.tagName) {
          await prefs.remove(_kDismissedTagKey);
          clearDismissed = true;
        }
        state = state.copyWith(
          status: AppUpdateStatus.available,
          installedVersion: result.installedVersion,
          availableRelease: release,
          lastCheckedAt: checkedAt,
          clearDismissedTag: clearDismissed,
          clearDownloadedFilePath: !sameTag,
          downloadedFilePath: sameTag ? previousPath : null,
          receivedBytes: 0,
          totalBytes: release.apkSizeBytes,
          clearErrorMessage: true,
        );
      } else {
        state = state.copyWith(
          status: AppUpdateStatus.upToDate,
          installedVersion: result.installedVersion,
          clearAvailableRelease: true,
          clearDownloadedFilePath: true,
          lastCheckedAt: checkedAt,
          receivedBytes: 0,
          clearTotalBytes: true,
          clearErrorMessage: true,
        );
      }
    } catch (err) {
      if (manual) {
        state = state.copyWith(
          status: AppUpdateStatus.error,
          errorMessage: describeError(
            err,
            fallback: 'Não foi possível verificar atualizações.',
          ),
        );
      } else {
        state = state.copyWith(
          status: previousRelease != null
              ? AppUpdateStatus.available
              : AppUpdateStatus.idle,
          clearErrorMessage: true,
        );
      }
    }
  }

  /// Ativa ou desativa a verificação automática silenciosa ao abrir o app.
  Future<void> setAutoCheckEnabled(bool enabled) async {
    if (!state.isSupported) return;
    state = state.copyWith(autoCheckEnabled: enabled);
    final prefs = await SharedPreferences.getInstance();
    await prefs.setBool(_kAutoCheckEnabledKey, enabled);
  }

  /// Oculta o banner para a tag atual até que uma versão mais nova seja lançada.
  Future<void> dismissBanner() async {
    final tag = state.availableRelease?.tagName;
    if (tag == null) return;
    state = state.copyWith(dismissedTag: tag);
    final prefs = await SharedPreferences.getInstance();
    await prefs.setString(_kDismissedTagKey, tag);
  }

  /// Baixa o APK da release disponível (se ainda não estiver em cache), valida
  /// o SHA-256 e inicia a instalação ou solicita a permissão do Android.
  Future<void> startDownloadAndInstall() async {
    if (!state.isSupported) return;
    final release = state.availableRelease;
    if (release == null || state.isBusy) return;

    final existingPath = state.downloadedFilePath;
    if (existingPath != null && await _platform.fileExists(existingPath)) {
      await _proceedToInstall(existingPath);
      return;
    }

    final cancelToken = CancelToken();
    _downloadCancelToken = cancelToken;

    state = state.copyWith(
      status: AppUpdateStatus.downloading,
      receivedBytes: 0,
      totalBytes: release.apkSizeBytes,
      clearDownloadedFilePath: true,
      clearErrorMessage: true,
    );

    try {
      final path = await _service.downloadAndVerifyApk(
        release,
        cancelToken: cancelToken,
        onProgress: (received, total) {
          if (cancelToken.isCancelled) return;
          state = state.copyWith(
            status: AppUpdateStatus.downloading,
            receivedBytes: received,
            totalBytes: total > 0 ? total : release.apkSizeBytes,
          );
        },
        onVerifying: () {
          if (cancelToken.isCancelled) return;
          state = state.copyWith(status: AppUpdateStatus.verifying);
        },
      );

      _downloadCancelToken = null;
      if (cancelToken.isCancelled) return;

      await _proceedToInstall(path);
    } on DioException catch (err) {
      _downloadCancelToken = null;
      if (CancelToken.isCancel(err)) {
        state = state.copyWith(
          status: AppUpdateStatus.available,
          receivedBytes: 0,
          clearErrorMessage: true,
        );
        return;
      }
      state = state.copyWith(
        status: AppUpdateStatus.error,
        errorMessage: describeError(
          err,
          fallback: 'Não foi possível baixar a atualização.',
        ),
      );
    } catch (err) {
      _downloadCancelToken = null;
      state = state.copyWith(
        status: AppUpdateStatus.error,
        errorMessage: describeError(
          err,
          fallback: 'Não foi possível baixar a atualização.',
        ),
      );
    }
  }

  /// Cancela o download em andamento e retorna ao estado `available`.
  void cancelDownload() {
    final token = _downloadCancelToken;
    _downloadCancelToken = null;
    if (token != null && !token.isCancelled) {
      token.cancel('user_cancelled');
    }
    if (state.status == AppUpdateStatus.downloading ||
        state.status == AppUpdateStatus.verifying) {
      state = state.copyWith(
        status: state.availableRelease != null
            ? AppUpdateStatus.available
            : AppUpdateStatus.idle,
        receivedBytes: 0,
        clearErrorMessage: true,
      );
    }
  }

  /// Abre as configurações do Android para permitir instalação de apps de
  /// fontes desconhecidas por este aplicativo.
  Future<void> openUnknownSourcesSettings() async {
    if (!state.isSupported) return;
    try {
      await _platform.openUnknownSourcesSettings();
    } catch (err) {
      state = state.copyWith(
        status: AppUpdateStatus.error,
        errorMessage: describeError(
          err,
          fallback: 'Não foi possível abrir as configurações do Android.',
        ),
      );
    }
  }

  /// Tenta abrir o instalador do Android para o APK já baixado.
  /// Se o cache tiver sido limpo pelo sistema, baixa novamente antes de instalar.
  Future<void> installDownloadedApk() async {
    final path = state.downloadedFilePath;
    if (!state.isSupported || path == null) return;
    if (!await _platform.fileExists(path)) {
      await startDownloadAndInstall();
      return;
    }
    await _proceedToInstall(path);
  }

  Future<void> _proceedToInstall(String filePath) async {
    try {
      final allowed = await _platform.canRequestPackageInstalls();
      if (!allowed) {
        state = state.copyWith(
          status: AppUpdateStatus.awaitingPermission,
          downloadedFilePath: filePath,
          clearErrorMessage: true,
        );
        return;
      }

      state = state.copyWith(
        status: AppUpdateStatus.readyToInstall,
        downloadedFilePath: filePath,
        clearErrorMessage: true,
      );

      final launched = await _platform.installApk(filePath);
      if (!launched) {
        state = state.copyWith(
          status: AppUpdateStatus.error,
          downloadedFilePath: filePath,
          errorMessage: 'Não foi possível abrir o instalador do Android.',
        );
      }
    } catch (err) {
      state = state.copyWith(
        status: AppUpdateStatus.error,
        downloadedFilePath: filePath,
        errorMessage: describeError(
          err,
          fallback: 'Não foi possível iniciar a instalação da atualização.',
        ),
      );
    }
  }

  /// Chamado quando o aplicativo retorna ao primeiro plano (`AppLifecycleState.resumed`).
  ///
  /// Se estava aguardando permissão de fontes desconhecidas e o usuário a
  /// concedeu, prossegue automaticamente para a instalação; caso contrário,
  /// dispara a verificação silenciosa protegida pelo cooldown de 6 horas.
  Future<void> onAppResumed() async {
    if (!state.isSupported) return;
    if (state.status == AppUpdateStatus.awaitingPermission &&
        state.downloadedFilePath != null) {
      try {
        final allowed = await _platform.canRequestPackageInstalls();
        if (allowed) {
          await _proceedToInstall(state.downloadedFilePath!);
        }
      } catch (_) {
        // Mantém o estado awaitingPermission para o usuário tentar novamente.
      }
      return;
    }
    await initializeAndCheckIfNeeded();
  }
}

final appUpdateProvider = NotifierProvider<AppUpdateNotifier, AppUpdateState>(
  AppUpdateNotifier.new,
);
