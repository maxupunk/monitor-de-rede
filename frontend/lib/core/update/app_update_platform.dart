import 'package:netmonitor_app/core/update/app_update_models.dart';

import 'app_update_platform_stub.dart'
    if (dart.library.io) 'app_update_platform_io.dart'
    as impl;

/// Porta de plataforma para atualização nativa no Android.
///
/// Na Web e em plataformas não-Android, a implementação retorna
/// `isSupported == false` sem importar `dart:io`.
abstract class AppUpdatePlatform {
  const AppUpdatePlatform();

  bool get isSupported;

  Future<InstalledAppVersion?> getInstalledVersion();

  Future<String?> getUpdatesDir();

  Future<bool> verifySha256(String filePath, String expectedSha256);

  Future<bool> canRequestPackageInstalls();

  Future<bool> openUnknownSourcesSettings();

  Future<bool> installApk(String filePath);

  Future<void> deleteStaleApks(String updatesDir, {String? keepFilePath});

  Future<void> deleteFileIfExists(String filePath);

  Future<void> renameFile(String fromPath, String toPath);

  Future<bool> fileExists(String filePath);

  String joinPath(String dir, String fileName);
}

AppUpdatePlatform createAppUpdatePlatform() => impl.createPlatform();
