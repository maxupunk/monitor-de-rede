import 'package:flutter/foundation.dart';
import 'package:netmonitor_app/core/update/app_version.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';

/// Erro de domínio para falhas de verificação, download, plataforma ou integridade do APK.
class AppUpdateException implements Exception {
  const AppUpdateException(this.message);

  final String message;

  @override
  String toString() => message;
}

/// Versão atualmente instalada no dispositivo Android.
@immutable
class InstalledAppVersion {
  const InstalledAppVersion({
    required this.versionName,
    required this.versionCode,
  });

  final String versionName;
  final int versionCode;

  AppVersion? get parsed => AppVersion.tryParse(versionName);

  /// Rótulo curto para cabeçalhos e drawer (`v1.0.2`).
  String get shortLabel {
    final trimmed = versionName.trim();
    if (trimmed.isEmpty) return 'v0.0.0';
    return trimmed.startsWith('v') || trimmed.startsWith('V')
        ? trimmed
        : 'v$trimmed';
  }

  /// Rótulo completo para a tela de configurações (`v1.0.2 (build 1000002)`).
  String get displayLabel => '$shortLabel (build $versionCode)';

  @override
  bool operator ==(Object other) {
    return identical(this, other) ||
        (other is InstalledAppVersion &&
            other.versionName == versionName &&
            other.versionCode == versionCode);
  }

  @override
  int get hashCode => Object.hash(versionName, versionCode);
}

/// Release do GitHub contendo um asset `.apk` instalável.
@immutable
class AppUpdateRelease {
  const AppUpdateRelease({
    required this.tagName,
    required this.version,
    required this.name,
    required this.body,
    required this.htmlUrl,
    required this.apkAssetName,
    required this.apkDownloadUrl,
    this.publishedAt,
    this.apkSizeBytes,
    this.sha256,
    this.sha256AssetUrl,
  });

  final String tagName;
  final AppVersion version;
  final String name;
  final String body;
  final String htmlUrl;
  final DateTime? publishedAt;
  final String apkAssetName;
  final String apkDownloadUrl;
  final int? apkSizeBytes;

  /// Hash SHA-256 em hex minúsculo (64 chars) vindo do campo `digest` do asset.
  final String? sha256;

  /// URL do arquivo `<apkName>.sha256` caso o hash não venha em `digest`.
  final String? sha256AssetUrl;

  bool get hasChecksumSource =>
      (sha256 != null && sha256!.isNotEmpty) ||
      (sha256AssetUrl != null && sha256AssetUrl!.isNotEmpty);

  static final RegExp _sha256HexPattern = RegExp(r'^[0-9a-fA-F]{64}$');
  static final RegExp _sha256PrefixPattern = RegExp(
    r'^sha256:\s*',
    caseSensitive: false,
  );

  static bool _isHttpsUrl(String raw) {
    final uri = Uri.tryParse(raw);
    return uri != null &&
        uri.scheme.toLowerCase() == 'https' &&
        uri.host.isNotEmpty;
  }

  /// Extrai um hash SHA-256 de 64 caracteres hex de um arquivo `.sha256`
  /// (`<hash>  netmonitor-v1.0.2.apk`) ou de uma string `sha256: <hash>`.
  static String? parseSha256Text(String content) {
    final trimmed = content.trim();
    if (trimmed.isEmpty) return null;
    final withoutPrefix = trimmed.replaceFirst(_sha256PrefixPattern, '');
    if (withoutPrefix.isEmpty) return null;
    final firstToken = withoutPrefix.split(RegExp(r'\s+')).first;
    if (!_sha256HexPattern.hasMatch(firstToken)) return null;
    return firstToken.toLowerCase();
  }

  /// Extrai o SHA-256 do campo nativo `digest` da GitHub Releases API
  /// (`"sha256:<64-hex>"`).
  static String? parseAssetDigest(Object? digest) {
    if (digest is! String) return null;
    return parseSha256Text(digest);
  }

  /// Faz parsing do JSON retornado por `GET /repos/{owner}/{repo}/releases/latest`.
  /// Retorna `null` se a release for rascunho/pré-release, não tiver versão válida
  /// ou não possuir asset `.apk` com URL HTTPS válida.
  static AppUpdateRelease? tryFromGitHubJson(Map<String, dynamic> json) {
    if (parseBool(json['draft']) || parseBool(json['prerelease'])) return null;

    final tagName = ((json['tag_name'] as String?) ?? '').trim();
    final version = AppVersion.tryParse(tagName);
    if (version == null) return null;

    final rawAssets = json['assets'];
    if (rawAssets is! List) return null;

    final assets = rawAssets
        .whereType<Map>()
        .map((entry) => asJsonMap(entry))
        .toList(growable: false);

    Map<String, dynamic>? preferredApk;
    Map<String, dynamic>? fallbackApk;

    for (final asset in assets) {
      final assetName = ((asset['name'] as String?) ?? '').trim();
      final downloadUrl = ((asset['browser_download_url'] as String?) ?? '')
          .trim();
      if (assetName.isEmpty || !_isHttpsUrl(downloadUrl)) continue;

      final lower = assetName.toLowerCase();
      if (!lower.endsWith('.apk')) continue;

      if (lower.startsWith('netmonitor-') && preferredApk == null) {
        preferredApk = asset;
      } else {
        fallbackApk ??= asset;
      }
    }

    final chosenApk = preferredApk ?? fallbackApk;
    if (chosenApk == null) return null;

    final apkAssetName = (chosenApk['name'] as String).trim();
    final apkDownloadUrl = (chosenApk['browser_download_url'] as String).trim();
    final apkSizeBytes = parseIntOrNull(chosenApk['size']);
    final inlineSha256 = parseAssetDigest(chosenApk['digest']);

    final expectedChecksumName = '$apkAssetName.sha256'.toLowerCase();
    String? sha256AssetUrl;
    for (final asset in assets) {
      final assetName = ((asset['name'] as String?) ?? '').trim().toLowerCase();
      if (assetName != expectedChecksumName) continue;
      final url = ((asset['browser_download_url'] as String?) ?? '').trim();
      if (_isHttpsUrl(url)) {
        sha256AssetUrl = url;
        break;
      }
    }

    final rawName = ((json['name'] as String?) ?? '').trim();
    final rawBody = (json['body'] as String?) ?? '';
    final rawHtmlUrl = ((json['html_url'] as String?) ?? '').trim();
    final htmlUrl = _isHttpsUrl(rawHtmlUrl) ? rawHtmlUrl : '';
    final publishedRaw = json['published_at'] as String?;
    final publishedAt = publishedRaw != null
        ? DateTime.tryParse(publishedRaw)?.toLocal()
        : null;

    return AppUpdateRelease(
      tagName: tagName,
      version: version,
      name: rawName.isEmpty ? tagName : rawName,
      body: rawBody,
      htmlUrl: htmlUrl,
      publishedAt: publishedAt,
      apkAssetName: apkAssetName,
      apkDownloadUrl: apkDownloadUrl,
      apkSizeBytes: apkSizeBytes,
      sha256: inlineSha256,
      sha256AssetUrl: sha256AssetUrl,
    );
  }
}

/// Resultado de uma verificação de versão contra a GitHub Releases API.
@immutable
class AppUpdateCheckResult {
  const AppUpdateCheckResult({
    required this.installedVersion,
    required this.hasUpdate,
    this.latestRelease,
  });

  final InstalledAppVersion installedVersion;
  final AppUpdateRelease? latestRelease;
  final bool hasUpdate;
}

/// Ciclo de vida da verificação, download e instalação de atualização Android.
enum AppUpdateStatus {
  idle,
  checking,
  upToDate,
  available,
  downloading,
  verifying,
  awaitingPermission,
  readyToInstall,
  error,
}

/// Estado reativo gerenciado por `AppUpdateNotifier`.
@immutable
class AppUpdateState {
  const AppUpdateState({
    required this.isSupported,
    this.status = AppUpdateStatus.idle,
    this.installedVersion,
    this.availableRelease,
    this.autoCheckEnabled = true,
    this.lastCheckedAt,
    this.dismissedTag,
    this.receivedBytes = 0,
    this.totalBytes,
    this.downloadedFilePath,
    this.errorMessage,
  });

  final bool isSupported;
  final AppUpdateStatus status;
  final InstalledAppVersion? installedVersion;
  final AppUpdateRelease? availableRelease;
  final bool autoCheckEnabled;
  final DateTime? lastCheckedAt;
  final String? dismissedTag;
  final int receivedBytes;
  final int? totalBytes;
  final String? downloadedFilePath;
  final String? errorMessage;

  bool get hasUpdate => availableRelease != null;

  bool get isBusy =>
      status == AppUpdateStatus.checking ||
      status == AppUpdateStatus.downloading ||
      status == AppUpdateStatus.verifying;

  double? get downloadProgress {
    final total = totalBytes;
    if (total == null || total <= 0) return null;
    return (receivedBytes / total).clamp(0.0, 1.0);
  }

  int? get downloadPercent {
    final progress = downloadProgress;
    if (progress == null) return null;
    return (progress * 100).round().clamp(0, 100);
  }

  bool get shouldShowBanner {
    if (!isSupported) return false;
    final release = availableRelease;
    if (release == null) return false;
    if (dismissedTag == release.tagName) return false;
    return status == AppUpdateStatus.available ||
        status == AppUpdateStatus.downloading ||
        status == AppUpdateStatus.verifying ||
        status == AppUpdateStatus.awaitingPermission ||
        status == AppUpdateStatus.readyToInstall;
  }

  AppUpdateState copyWith({
    bool? isSupported,
    AppUpdateStatus? status,
    InstalledAppVersion? installedVersion,
    AppUpdateRelease? availableRelease,
    bool clearAvailableRelease = false,
    bool? autoCheckEnabled,
    DateTime? lastCheckedAt,
    String? dismissedTag,
    bool clearDismissedTag = false,
    int? receivedBytes,
    int? totalBytes,
    bool clearTotalBytes = false,
    String? downloadedFilePath,
    bool clearDownloadedFilePath = false,
    String? errorMessage,
    bool clearErrorMessage = false,
  }) {
    return AppUpdateState(
      isSupported: isSupported ?? this.isSupported,
      status: status ?? this.status,
      installedVersion: installedVersion ?? this.installedVersion,
      availableRelease: clearAvailableRelease
          ? null
          : (availableRelease ?? this.availableRelease),
      autoCheckEnabled: autoCheckEnabled ?? this.autoCheckEnabled,
      lastCheckedAt: lastCheckedAt ?? this.lastCheckedAt,
      dismissedTag: clearDismissedTag
          ? null
          : (dismissedTag ?? this.dismissedTag),
      receivedBytes: receivedBytes ?? this.receivedBytes,
      totalBytes: clearTotalBytes ? null : (totalBytes ?? this.totalBytes),
      downloadedFilePath: clearDownloadedFilePath
          ? null
          : (downloadedFilePath ?? this.downloadedFilePath),
      errorMessage: clearErrorMessage
          ? null
          : (errorMessage ?? this.errorMessage),
    );
  }
}
