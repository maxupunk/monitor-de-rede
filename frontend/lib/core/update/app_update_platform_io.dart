import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:netmonitor_app/core/update/app_update_models.dart';
import 'package:netmonitor_app/core/update/app_update_platform.dart';

/// Implementação IO/Android usando o canal nativo `com.netmonitor.app/updater`
/// exposto pela `MainActivity.kt`.
class AndroidAppUpdatePlatform extends AppUpdatePlatform {
  const AndroidAppUpdatePlatform({
    this.channel = const MethodChannel('com.netmonitor.app/updater'),
    this.isSupportedOverride,
  });

  final MethodChannel channel;
  final bool? isSupportedOverride;

  @override
  bool get isSupported =>
      isSupportedOverride ??
      (!kIsWeb && defaultTargetPlatform == TargetPlatform.android);

  Future<T> _invokeChannel<T>(
    Future<T> Function() call, {
    required String fallbackMessage,
  }) async {
    try {
      return await call();
    } on PlatformException catch (err) {
      final msg = err.message?.trim();
      throw AppUpdateException(
        (msg != null && msg.isNotEmpty) ? msg : fallbackMessage,
      );
    } on MissingPluginException {
      throw AppUpdateException(fallbackMessage);
    }
  }

  @override
  Future<InstalledAppVersion?> getInstalledVersion() async {
    if (!isSupported) return null;
    final raw = await _invokeChannel(
      () => channel.invokeMapMethod<Object?, Object?>('getInstalledVersion'),
      fallbackMessage:
          'Não foi possível ler a versão instalada do aplicativo no Android.',
    );
    if (raw == null) return null;
    final versionName = (raw['versionName'] as String?)?.trim() ?? '';
    final rawCode = raw['versionCode'];
    final versionCode = rawCode is num
        ? rawCode.toInt()
        : int.tryParse(rawCode?.toString() ?? '') ?? 0;
    if (versionName.isEmpty) return null;
    return InstalledAppVersion(
      versionName: versionName,
      versionCode: versionCode,
    );
  }

  @override
  Future<String?> getUpdatesDir() async {
    if (!isSupported) return null;
    final dir = await _invokeChannel(
      () => channel.invokeMethod<String>('getUpdatesDir'),
      fallbackMessage:
          'Não foi possível acessar o diretório temporário de atualizações.',
    );
    if (dir == null || dir.trim().isEmpty) return null;
    return dir;
  }

  @override
  Future<bool> verifySha256(String filePath, String expectedSha256) async {
    if (!isSupported) return false;
    final ok = await _invokeChannel(
      () => channel.invokeMethod<bool>('verifySha256', <String, Object?>{
        'filePath': filePath,
        'expectedSha256': expectedSha256,
      }),
      fallbackMessage:
          'Não foi possível verificar a integridade (SHA-256) do APK.',
    );
    return ok ?? false;
  }

  @override
  Future<bool> canRequestPackageInstalls() async {
    if (!isSupported) return false;
    final allowed = await _invokeChannel(
      () => channel.invokeMethod<bool>('canRequestPackageInstalls'),
      fallbackMessage:
          'Não foi possível verificar a permissão de instalação de aplicativos.',
    );
    return allowed ?? false;
  }

  @override
  Future<bool> openUnknownSourcesSettings() async {
    if (!isSupported) return false;
    final opened = await _invokeChannel(
      () => channel.invokeMethod<bool>('openUnknownSourcesSettings'),
      fallbackMessage:
          'Não foi possível abrir as configurações de instalação do Android.',
    );
    return opened ?? false;
  }

  @override
  Future<bool> installApk(String filePath) async {
    if (!isSupported) return false;
    final started = await _invokeChannel(
      () => channel.invokeMethod<bool>('installApk', <String, Object?>{
        'filePath': filePath,
      }),
      fallbackMessage: 'Não foi possível abrir o instalador do Android.',
    );
    return started ?? false;
  }

  @override
  Future<void> deleteStaleApks(
    String updatesDir, {
    String? keepFilePath,
  }) async {
    if (!isSupported) return;
    try {
      final dir = Directory(updatesDir);
      if (!await dir.exists()) return;
      await for (final entity in dir.list(followLinks: false)) {
        if (entity is! File) continue;
        final lower = entity.path.toLowerCase();
        if (!lower.endsWith('.apk') && !lower.endsWith('.apk.part')) continue;
        if (keepFilePath != null && entity.path == keepFilePath) continue;
        try {
          await entity.delete();
        } catch (_) {
          // Limpeza oportunista: não impede o novo download.
        }
      }
    } catch (_) {
      // Limpeza oportunista: não impede o novo download.
    }
  }

  @override
  Future<void> deleteFileIfExists(String filePath) async {
    if (!isSupported) return;
    try {
      final file = File(filePath);
      if (await file.exists()) {
        await file.delete();
      }
    } catch (_) {
      // Ignora erro de remoção em arquivo temporário.
    }
  }

  @override
  Future<void> renameFile(String fromPath, String toPath) async {
    if (!isSupported) return;
    try {
      final destination = File(toPath);
      if (await destination.exists()) {
        await destination.delete();
      }
      await File(fromPath).rename(toPath);
    } catch (_) {
      throw const AppUpdateException(
        'Não foi possível finalizar o arquivo de atualização no armazenamento temporário.',
      );
    }
  }

  @override
  Future<bool> fileExists(String filePath) async {
    if (!isSupported) return false;
    try {
      return await File(filePath).exists();
    } catch (_) {
      return false;
    }
  }

  @override
  String joinPath(String dir, String fileName) {
    final sep = Platform.pathSeparator;
    final cleanDir = dir.endsWith(sep) ? dir.substring(0, dir.length - 1) : dir;
    final cleanName = fileName.replaceAll(RegExp(r'[/\\]'), '_');
    return '$cleanDir$sep$cleanName';
  }
}

AppUpdatePlatform createPlatform() => const AndroidAppUpdatePlatform();
