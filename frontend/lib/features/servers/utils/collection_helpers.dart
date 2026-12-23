// Utilitários puros de coleções imutáveis para os Notifiers da área `servers` (DRY).

List<T> appendBounded<T>(List<T> current, Iterable<T> incoming, int maxItems) {
  final merged = <T>[...current, ...incoming];
  if (merged.length <= maxItems) {
    return List<T>.unmodifiable(merged);
  }
  return List<T>.unmodifiable(merged.sublist(merged.length - maxItems));
}

List<T> upsertSortedByName<T>(
  List<T> current,
  T item, {
  required int Function(T) idOf,
  required String Function(T) nameOf,
}) {
  final next = List<T>.from(current);
  final targetId = idOf(item);
  final idx = next.indexWhere((existing) => idOf(existing) == targetId);
  if (idx == -1) {
    next.add(item);
    next.sort(
      (a, b) => nameOf(a).toLowerCase().compareTo(nameOf(b).toLowerCase()),
    );
  } else {
    next[idx] = item;
  }
  return List<T>.unmodifiable(next);
}

/// Junta o log gravado ([saved]) com as linhas que já chegaram ao vivo
/// ([live]). O gravado fica até dois segundos atrás do ao vivo e os dois se
/// sobrepõem: o encontro é o maior trecho em comum entre o fim do gravado e o
/// ao vivo, e dali em diante vale o ao vivo. Comparar linha a linha apagaria as
/// repetidas de verdade ("Waiting…").
List<String> mergeConsoleLines(
  List<String> saved,
  List<String> live,
  int maxItems,
) {
  // Nada em comum com o começo do ao vivo: ele é todo mais novo.
  final start = live.isEmpty ? -1 : saved.indexOf(live.first);
  if (start < 0) return appendBounded<String>(saved, live, maxItems);

  var bestLength = 0;
  var newFrom = 0;
  for (var end = 1; end <= live.length; end++) {
    var length = 0;
    while (length < end &&
        length < saved.length &&
        live[end - 1 - length] == saved[saved.length - 1 - length]) {
      length++;
    }
    if (length > bestLength) {
      bestLength = length;
      newFrom = end;
    }
  }
  // O fim do gravado não está no ao vivo (uma queda no meio, ou o gravado já
  // passou dele): vale o que vem depois do começo em comum.
  if (bestLength == 0) {
    while (newFrom < live.length &&
        start + newFrom < saved.length &&
        live[newFrom] == saved[start + newFrom]) {
      newFrom++;
    }
  }
  return appendBounded<String>(saved, live.skip(newFrom), maxItems);
}
