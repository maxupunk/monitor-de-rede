import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/utils/file_download_io.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('o arquivo compartilhado no Android leva o nome pedido', () async {
    final temp = await Directory.systemTemp.createTemp('nm-share');
    addTearDown(() => temp.delete(recursive: true));
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    final shared = <String>[];
    const share = MethodChannel('dev.fluttercommunity.plus/share');
    const paths = MethodChannel('plugins.flutter.io/path_provider');
    messenger
      ..setMockMethodCallHandler(paths, (_) async => temp.path)
      ..setMockMethodCallHandler(share, (call) async {
        final args = call.arguments as Map<Object?, Object?>;
        shared.addAll((args['paths']! as List<Object?>).cast<String>());
        return '';
      });
    addTearDown(() {
      messenger
        ..setMockMethodCallHandler(paths, null)
        ..setMockMethodCallHandler(share, null);
    });

    await platformSaveOrShareBytes(
      bytes: Uint8List.fromList(<int>[1, 2, 3]),
      filename: 'netmonitor-backup.zip',
      mimeType: 'application/zip',
    );

    expect(shared.single, endsWith('/netmonitor-backup.zip'));
  });
}
