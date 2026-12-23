import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// Campo privado de `Notifier` que sobrevive à troca de sessão sem querer.
final RegExp _notifierClass = RegExp(
  r'^class (\w+) extends \w*Notifier<[^{]*\{\n(.*?)^\}',
  multiLine: true,
  dotAll: true,
);

/// Declaração de campo: com valor ou só `Tipo? _nome;`, no nível da classe.
final RegExp _field = RegExp(
  r'^  (late )?(final )?([A-Z]\w*[^;=()]*|int|bool|double|num) (_\w+)( =\s*([^;]*))?;',
  multiLine: true,
);

/// Final, mas mutável por dentro.
final RegExp _collection = RegExp(r'^(Map|Set|List|Queue)<');

const String _grows = 'sessão: só cresce';

String _bodyOf(String classBody, String signature) {
  final start = RegExp(signature, multiLine: true).firstMatch(classBody);
  if (start == null) return '';
  final rest = classBody.substring(start.end);
  final end = RegExp(r'^  \}|;\n\n', multiLine: true).firstMatch(rest);
  return end == null ? rest : rest.substring(0, end.start);
}

List<String> leakedSessionFields(String source, String path) {
  final leaks = <String>[];
  for (final match in _notifierClass.allMatches(source)) {
    final body = match.group(2)!;
    final build = _bodyOf(body, r'^  [\w<>?, ]+ build\(\)');
    // O que o `build()` chama ou agenda no `onDispose` também conta.
    final reached = StringBuffer(build);
    for (final call in RegExp(r'\b(_\w+)\b').allMatches(build)) {
      reached.write(_bodyOf(body, '^  void ${call.group(1)}\\(\\)'));
    }
    for (final field in _field.allMatches(body)) {
      // Getter (`ApiClient get _api => …`) não guarda nada.
      if (field.group(3)!.trimRight().endsWith(' get')) continue;
      final isFinal = field.group(2) != null;
      if (isFinal && !_collection.hasMatch(field.group(3)!)) continue;
      final name = field.group(4)!;
      final before = body.substring(0, field.start).trimRight();
      if (before.endsWith('$_grows.')) continue;
      if (RegExp('\\b$name\\b').hasMatch(reached.toString())) continue;
      leaks.add('$path: ${match.group(1)}.$name');
    }
  }
  return leaks;
}

void main() {
  test('o detector acusa o campo esquecido e aceita o que recomeça', () {
    const source = '''
class ANotifier extends Notifier<int> {
  final Map<int, String> _cache = <int, String>{};
  Future<void>? _loading;
  bool _loaded = false;
  // sessão: só cresce.
  int _ticket = 0;
  final LatestRequest _request = LatestRequest();
  ApiClient get _api => ref.read(apiClientProvider);

  @override
  int build() {
    _loaded = false;
    ref.onDispose(_close);
    return 0;
  }

  void _close() {
    _loading = null;
  }
}
''';
    expect(leakedSessionFields(source, 'a.dart'), <String>[
      'a.dart: ANotifier._cache',
    ]);
  });

  test('Notifier de tela zera os próprios campos no build()', () {
    final leaks = <String>[];
    for (final root in <String>['lib/features', 'lib/shared']) {
      for (final entity in Directory(root).listSync(recursive: true)) {
        if (entity is! File || !entity.path.endsWith('.dart')) continue;
        leaks.addAll(
          leakedSessionFields(
            entity.readAsStringSync().replaceAll('\r\n', '\n'),
            entity.path.replaceAll(r'\', '/'),
          ),
        );
      }
    }
    expect(
      leaks,
      isEmpty,
      reason:
          'O Riverpod reaproveita a instância do Notifier na troca de sessão: '
          'zere o campo no build(), senão a próxima conta herda o valor. Se '
          'for um contador que só cresce, ponha "// $_grows." na linha de cima.',
    );
  });
}
