import 'dart:typed_data';

import 'package:share_plus/share_plus.dart';

Future<void> platformSaveOrShareBytes({
  required Uint8List bytes,
  required String filename,
  required String mimeType,
}) async {
  final xfile = XFile.fromData(bytes, name: filename, mimeType: mimeType);
  await SharePlus.instance.share(
    ShareParams(
      files: <XFile>[xfile],
      // Fora da Web, `XFile.fromData` ignora `name`: o arquivo sairia com um
      // nome aleatório.
      fileNameOverrides: <String>[filename],
      subject: filename,
    ),
  );
}
