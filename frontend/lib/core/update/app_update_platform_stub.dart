import 'package:netmonitor_app/core/update/app_update_models.dart';
import 'package:netmonitor_app/core/update/app_update_platform.dart';

class _UnsupportedAppUpdatePlatform extends AppUpdatePlatform {
  const _UnsupportedAppUpdatePlatform();

  @override
  bool get isSupported => false;

  @override
  Future<InstalledAppVersion?> getInstalledVersion() async => null;

  @override
  Future<String?> getUpdatesDir() async => null;

  @override
  Future<bool> verifySha256(String filePath, String expectedSha256) async =>
      false;

  @override
  Future<bool> canRequestPackageInstalls() async => false;

  @override
  Future<bool> openUnknownSourcesSettings() async => false;

  @override
  Future<bool> installApk(String filePath) async => false;

  @override
  Future<void> deleteStaleApks(
    String updatesDir, {
    String? keepFilePath,
  }) async {}

  @override
  Future<void> deleteFileIfExists(String filePath) async {}

  @override
  Future<void> renameFile(String fromPath, String toPath) async {}

  @override
  Future<bool> fileExists(String filePath) async => false;

  @override
  String joinPath(String dir, String fileName) => '$dir/$fileName';
}

AppUpdatePlatform createPlatform() => const _UnsupportedAppUpdatePlatform();
