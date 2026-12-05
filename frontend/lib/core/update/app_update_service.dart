import 'package:dio/dio.dart';
import 'package:netmonitor_app/core/update/app_update_models.dart';
import 'package:netmonitor_app/core/update/app_update_platform.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';

/// Repositório GitHub padrão consultado para atualizações do APK Android.
const String defaultAppUpdateRepo = String.fromEnvironment(
  'APP_UPDATE_REPO',
  defaultValue: 'maxupunk/monitor-de-rede',
);

/// Callback de progresso do download (`total` pode ser `-1` quando desconhecido).
typedef AppUpdateProgressCallback = void Function(int received, int total);

/// Estratégia de download de arquivo (injetável para testes unitários sem I/O).
typedef ApkFileDownloader =
    Future<void> Function({
      required String url,
      required String savePath,
      required AppUpdateProgressCallback onProgress,
      CancelToken? cancelToken,
    });

/// Erro de domínio para falhas de verificação, download ou integridade do APK.
class AppUpdateException implements Exception {
  const AppUpdateException(this.message);

  final String message;

  @override
  String toString() => message;
}

/// Serviço de verificação e download de atualizações Android via GitHub Releases.
///
/// Usa uma instância dedicada de [Dio] (nunca `apiClientProvider`, para não
/// vazar credenciais da central NetMonitor para o GitHub).
class AppUpdateService {
  AppUpdateService({
    required this.platform,
    Dio? dio,
    String repo = defaultAppUpdateRepo,
    this.downloader,
  }) : _repo = repo.trim().isEmpty ? defaultAppUpdateRepo : repo.trim(),
       _dio = dio ?? _createDefaultDio();

  final AppUpdatePlatform platform;
  final String _repo;
  final Dio _dio;
  final ApkFileDownloader? downloader;

  static Dio _createDefaultDio() {
    return Dio(
      BaseOptions(
        connectTimeout: const Duration(seconds: 15),
        receiveTimeout: const Duration(seconds: 30),
        sendTimeout: const Duration(seconds: 15),
        headers: const <String, Object?>{
          'Accept': 'application/vnd.github+json',
          'X-GitHub-Api-Version': '2022-11-28',
        },
      ),
    );
  }

  String get latestReleaseEndpoint =>
      'https://api.github.com/repos/$_repo/releases/latest';

  /// Sanitiza o nome do asset `.apk` impedindo path traversal ou caracteres inválidos.
  static String sanitizeApkFileName(String rawName) {
    final base = rawName
        .replaceAll(RegExp(r'[/\\]+'), '_')
        .replaceAll('..', '_')
        .replaceAll(RegExp(r'[^0-9A-Za-z._-]'), '_')
        .trim();
    if (base.isEmpty || base == '.apk') {
      return 'netmonitor-update.apk';
    }
    return base.toLowerCase().endsWith('.apk') ? base : '$base.apk';
  }

  /// Consulta a última release publicada no GitHub e compara com a versão
  /// instalada no dispositivo Android.
  Future<AppUpdateCheckResult> checkForUpdate({
    CancelToken? cancelToken,
  }) async {
    final installed = await platform.getInstalledVersion();
    if (installed == null) {
      throw const AppUpdateException(
        'Não foi possível identificar a versão instalada do aplicativo.',
      );
    }

    try {
      final response = await _dio.get<dynamic>(
        latestReleaseEndpoint,
        cancelToken: cancelToken,
      );
      final data = asJsonMap(response.data);
      final release = AppUpdateRelease.tryFromGitHubJson(data);
      if (release == null) {
        return AppUpdateCheckResult(
          installedVersion: installed,
          hasUpdate: false,
        );
      }

      final installedSemver = installed.parsed;
      final isNewer =
          installedSemver != null &&
          release.version.isNewerThan(installedSemver);
      return AppUpdateCheckResult(
        installedVersion: installed,
        latestRelease: release,
        hasUpdate: isNewer,
      );
    } on DioException catch (err) {
      if (CancelToken.isCancel(err)) rethrow;
      final status = err.response?.statusCode;
      if (status == 404) {
        return AppUpdateCheckResult(
          installedVersion: installed,
          hasUpdate: false,
        );
      }
      if (status == 403 || status == 429) {
        throw const AppUpdateException(
          'Limite de consultas da API do GitHub atingido. Tente novamente mais tarde.',
        );
      }
      throw const AppUpdateException(
        'Não foi possível consultar o GitHub para verificar atualizações.',
      );
    }
  }

  /// Resolve o hash SHA-256 esperado usando primeiro o `digest` nativo do asset
  /// no GitHub e, como fallback, baixando o arquivo `<apk>.sha256`.
  Future<String?> resolveExpectedSha256(
    AppUpdateRelease release, {
    CancelToken? cancelToken,
  }) async {
    if (release.sha256 != null && release.sha256!.isNotEmpty) {
      return release.sha256;
    }
    final checksumUrl = release.sha256AssetUrl;
    if (checksumUrl == null || checksumUrl.isEmpty) {
      return null;
    }

    try {
      final response = await _dio.get<String>(
        checksumUrl,
        cancelToken: cancelToken,
        options: Options(
          responseType: ResponseType.plain,
          receiveTimeout: const Duration(seconds: 20),
        ),
      );
      final body = response.data ?? '';
      return AppUpdateRelease.parseSha256Text(body);
    } on DioException catch (err) {
      if (CancelToken.isCancel(err)) rethrow;
      if (err.response?.statusCode == 404) return null;
      throw const AppUpdateException(
        'Não foi possível baixar o arquivo de verificação SHA-256 da release.',
      );
    }
  }

  /// Limpa APKs antigos em cache, baixa o novo APK com progresso e valida o
  /// SHA-256 quando disponível. Retorna o caminho local pronto para instalação.
  Future<String> downloadAndVerifyApk(
    AppUpdateRelease release, {
    required AppUpdateProgressCallback onProgress,
    void Function()? onVerifying,
    CancelToken? cancelToken,
  }) async {
    final updatesDir = await platform.getUpdatesDir();
    if (updatesDir == null || updatesDir.trim().isEmpty) {
      throw const AppUpdateException(
        'Não foi possível acessar o diretório temporário de atualizações.',
      );
    }

    await platform.deleteStaleApks(updatesDir);

    final fileName = sanitizeApkFileName(release.apkAssetName);
    final targetPath = platform.joinPath(updatesDir, fileName);

    try {
      final activeDownloader = downloader ?? _defaultDownload;
      await activeDownloader(
        url: release.apkDownloadUrl,
        savePath: targetPath,
        cancelToken: cancelToken,
        onProgress: (received, total) {
          final effectiveTotal = total > 0
              ? total
              : (release.apkSizeBytes ?? -1);
          onProgress(received, effectiveTotal);
        },
      );
    } on DioException catch (err) {
      await platform.deleteFileIfExists(targetPath);
      if (CancelToken.isCancel(err)) rethrow;
      throw const AppUpdateException(
        'Falha ao baixar o arquivo de atualização (APK). Verifique sua conexão.',
      );
    } catch (err) {
      await platform.deleteFileIfExists(targetPath);
      if (err is AppUpdateException) rethrow;
      throw const AppUpdateException(
        'Falha ao baixar o arquivo de atualização (APK).',
      );
    }

    final expectedSha256 = await resolveExpectedSha256(
      release,
      cancelToken: cancelToken,
    );
    if (expectedSha256 != null) {
      onVerifying?.call();
      final valid = await platform.verifySha256(targetPath, expectedSha256);
      if (!valid) {
        await platform.deleteFileIfExists(targetPath);
        throw const AppUpdateException(
          'A verificação de integridade (SHA-256) do APK falhou. Tente baixar novamente.',
        );
      }
    }

    return targetPath;
  }

  Future<void> _defaultDownload({
    required String url,
    required String savePath,
    required AppUpdateProgressCallback onProgress,
    CancelToken? cancelToken,
  }) async {
    await _dio.download(
      url,
      savePath,
      cancelToken: cancelToken,
      deleteOnError: true,
      options: Options(
        receiveTimeout: const Duration(minutes: 10),
        headers: const <String, Object?>{'Accept': 'application/octet-stream'},
      ),
      onReceiveProgress: onProgress,
    );
  }
}
