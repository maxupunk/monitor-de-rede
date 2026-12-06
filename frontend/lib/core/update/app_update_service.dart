import 'package:dio/dio.dart';
import 'package:netmonitor_app/core/update/app_update_models.dart';
import 'package:netmonitor_app/core/update/app_update_platform.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';

export 'package:netmonitor_app/core/update/app_update_models.dart'
    show AppUpdateException;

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
       _ownsDio = dio == null,
       _dio = dio ?? _createDefaultDio();

  final AppUpdatePlatform platform;
  final String _repo;
  final bool _ownsDio;
  final Dio _dio;
  final ApkFileDownloader? downloader;

  static Dio _createDefaultDio() {
    return Dio(
      BaseOptions(
        connectTimeout: const Duration(seconds: 15),
        receiveTimeout: const Duration(seconds: 30),
        sendTimeout: const Duration(seconds: 15),
        headers: const <String, Object?>{'User-Agent': 'NetMonitor-Android'},
      ),
    );
  }

  /// Fecha o cliente HTTP dedicado quando criado internamente pelo serviço.
  void close() {
    if (_ownsDio) {
      _dio.close(force: true);
    }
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
        options: Options(
          headers: const <String, Object?>{
            'Accept': 'application/vnd.github+json',
            'X-GitHub-Api-Version': '2022-11-28',
          },
        ),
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
  ///
  /// Se a release anunciar um arquivo `.sha256` e o download falhar ou retornar
  /// conteúdo inválido, lança [AppUpdateException] em vez de ignorar a checagem.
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
          headers: const <String, Object?>{'Accept': 'text/plain, */*'},
        ),
      );
      final parsed = AppUpdateRelease.parseSha256Text(response.data ?? '');
      if (parsed == null) {
        throw const AppUpdateException(
          'O arquivo de verificação SHA-256 da release está inválido ou corrompido.',
        );
      }
      return parsed;
    } on DioException catch (err) {
      if (CancelToken.isCancel(err)) rethrow;
      throw const AppUpdateException(
        'Não foi possível baixar o arquivo de verificação SHA-256 da release.',
      );
    }
  }

  /// Verifica a integridade de um APK local contra o SHA-256 anunciado pela
  /// release. Retorna `true` se a release não anunciou checksum ou se o hash
  /// conferir; retorna `false` se o hash divergir.
  Future<bool> verifyApkIntegrity(
    String filePath,
    AppUpdateRelease release, {
    CancelToken? cancelToken,
  }) async {
    final expectedSha256 = await resolveExpectedSha256(
      release,
      cancelToken: cancelToken,
    );
    if (expectedSha256 == null) {
      return true;
    }
    return platform.verifySha256(filePath, expectedSha256);
  }

  /// Limpa APKs antigos em cache, baixa o novo APK de forma atômica em `.part`,
  /// valida o SHA-256 em `.part` quando anunciado e só então renomeia para `.apk`.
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
    final partPath = '$targetPath.part';
    var promoted = false;

    void throwIfCancelled() {
      if (cancelToken?.isCancelled ?? false) {
        throw DioException.requestCancelled(
          requestOptions: RequestOptions(path: release.apkDownloadUrl),
          reason: 'cancelled',
        );
      }
    }

    try {
      final activeDownloader = downloader ?? _defaultDownload;
      await activeDownloader(
        url: release.apkDownloadUrl,
        savePath: partPath,
        cancelToken: cancelToken,
        onProgress: (received, total) {
          final effectiveTotal = total > 0
              ? total
              : (release.apkSizeBytes ?? -1);
          onProgress(received, effectiveTotal);
        },
      );

      throwIfCancelled();

      final expectedSha256 = await resolveExpectedSha256(
        release,
        cancelToken: cancelToken,
      );
      throwIfCancelled();

      if (expectedSha256 != null) {
        onVerifying?.call();
        final valid = await platform.verifySha256(partPath, expectedSha256);
        throwIfCancelled();
        if (!valid) {
          throw const AppUpdateException(
            'A verificação de integridade (SHA-256) do APK falhou. Tente baixar novamente.',
          );
        }
      }

      await platform.renameFile(partPath, targetPath);
      promoted = true;
      return targetPath;
    } on DioException catch (err) {
      if (CancelToken.isCancel(err)) rethrow;
      throw const AppUpdateException(
        'Falha ao baixar o arquivo de atualização (APK). Verifique sua conexão.',
      );
    } catch (err) {
      if (err is AppUpdateException) rethrow;
      throw const AppUpdateException(
        'Falha ao baixar o arquivo de atualização (APK).',
      );
    } finally {
      if (!promoted) {
        await platform.deleteFileIfExists(partPath);
      }
    }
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
