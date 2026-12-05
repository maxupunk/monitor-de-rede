import 'package:flutter/foundation.dart';

/// Versão semântica (SemVer 2.0.0) usada para comparar a versão instalada com
/// releases publicadas no GitHub (`v1.2.3`, `1.2.3+4`, `v1.2.3-rc.1`).
@immutable
class AppVersion implements Comparable<AppVersion> {
  const AppVersion({
    required this.major,
    required this.minor,
    required this.patch,
    this.preRelease = const <String>[],
    this.buildMetadata,
  });

  final int major;
  final int minor;
  final int patch;
  final List<String> preRelease;
  final String? buildMetadata;

  static final RegExp _numericIdent = RegExp(r'^[0-9]+$');
  static final RegExp _validPreIdent = RegExp(r'^[0-9A-Za-z-]+$');
  static final RegExp _validBuildIdent = RegExp(r'^[0-9A-Za-z.-]+$');

  /// Faz o parsing de strings como `v1.2.3`, `1.2.3+4`, `v1.2.3-beta.1+5` ou
  /// `1.2`. Retorna `null` para formatos inválidos.
  static AppVersion? tryParse(String raw) {
    var input = raw.trim();
    if (input.isEmpty) return null;
    if (input.startsWith('v') || input.startsWith('V')) {
      input = input.substring(1);
    }
    if (input.isEmpty) return null;

    String? buildMetadata;
    final plusIndex = input.indexOf('+');
    if (plusIndex >= 0) {
      buildMetadata = input.substring(plusIndex + 1);
      if (buildMetadata.isEmpty || !_validBuildIdent.hasMatch(buildMetadata)) {
        return null;
      }
      input = input.substring(0, plusIndex);
    }

    var preRelease = const <String>[];
    final dashIndex = input.indexOf('-');
    if (dashIndex >= 0) {
      final preRaw = input.substring(dashIndex + 1);
      if (preRaw.isEmpty) return null;
      final parts = preRaw.split('.');
      for (final part in parts) {
        if (part.isEmpty || !_validPreIdent.hasMatch(part)) {
          return null;
        }
      }
      preRelease = List<String>.unmodifiable(parts);
      input = input.substring(0, dashIndex);
    }

    final coreParts = input.split('.');
    if (coreParts.length < 2 || coreParts.length > 3) return null;

    final numbers = <int>[];
    for (final part in coreParts) {
      if (!_numericIdent.hasMatch(part)) return null;
      final parsed = int.tryParse(part);
      if (parsed == null || parsed < 0) return null;
      numbers.add(parsed);
    }

    return AppVersion(
      major: numbers[0],
      minor: numbers[1],
      patch: numbers.length == 3 ? numbers[2] : 0,
      preRelease: preRelease,
      buildMetadata: buildMetadata,
    );
  }

  bool get isPreRelease => preRelease.isNotEmpty;

  /// Versão sem prefixo `v` e sem metadados de build (`1.2.3` ou `1.2.3-rc.1`).
  String get normalized => preRelease.isEmpty
      ? '$major.$minor.$patch'
      : '$major.$minor.$patch-${preRelease.join('.')}';

  /// Tag canônica com prefixo `v` (`v1.2.3`).
  String get tag => 'v$normalized';

  bool isNewerThan(AppVersion other) => compareTo(other) > 0;

  @override
  int compareTo(AppVersion other) {
    final majorCmp = major.compareTo(other.major);
    if (majorCmp != 0) return majorCmp;
    final minorCmp = minor.compareTo(other.minor);
    if (minorCmp != 0) return minorCmp;
    final patchCmp = patch.compareTo(other.patch);
    if (patchCmp != 0) return patchCmp;

    if (preRelease.isEmpty && other.preRelease.isEmpty) return 0;
    if (preRelease.isEmpty) return 1;
    if (other.preRelease.isEmpty) return -1;

    final minLen = preRelease.length < other.preRelease.length
        ? preRelease.length
        : other.preRelease.length;
    for (var i = 0; i < minLen; i++) {
      final a = preRelease[i];
      final b = other.preRelease[i];
      if (a == b) continue;

      final aNum = _numericIdent.hasMatch(a) ? int.tryParse(a) : null;
      final bNum = _numericIdent.hasMatch(b) ? int.tryParse(b) : null;
      if (aNum != null && bNum != null) {
        return aNum.compareTo(bNum);
      }
      if (aNum != null && bNum == null) return -1;
      if (aNum == null && bNum != null) return 1;
      return a.compareTo(b);
    }

    return preRelease.length.compareTo(other.preRelease.length);
  }

  bool operator >(AppVersion other) => compareTo(other) > 0;
  bool operator >=(AppVersion other) => compareTo(other) >= 0;
  bool operator <(AppVersion other) => compareTo(other) < 0;
  bool operator <=(AppVersion other) => compareTo(other) <= 0;

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    if (other is! AppVersion) return false;
    return major == other.major &&
        minor == other.minor &&
        patch == other.patch &&
        buildMetadata == other.buildMetadata &&
        listEquals(preRelease, other.preRelease);
  }

  @override
  int get hashCode => Object.hash(
    major,
    minor,
    patch,
    buildMetadata,
    Object.hashAll(preRelease),
  );

  @override
  String toString() =>
      buildMetadata == null ? normalized : '$normalized+$buildMetadata';
}
