import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/realtime/stream_resync.dart';
import 'package:netmonitor_app/features/servers/models/project_prune_models.dart';

/// A central dá sinal de uma limpeza em andamento a cada 10 s. Sem nenhum por
/// este tempo, ninguém mais a acompanha.
const Duration projectPruneSilence = Duration(minutes: 2);

/// As limpezas de resíduo (ADR 032), por servidor e projeto. O andamento e o
/// resultado chegam só pelo SSE (`docker:project-prune`, snapshot por projeto):
/// a tela pode ser fechada e reaberta no meio.
class ProjectPrunesNotifier extends Notifier<Map<String, ProjectPruneRun>> {
  @override
  Map<String, ProjectPruneRun> build() {
    // A central que reiniciou no meio não guarda a limpeza: se ela ainda
    // existir, o snapshot da reconexão a traz de volta.
    onSseReconnected(ref, _forgetProgress);
    ref.onDispose(() {
      for (final deadline in _deadlines.values) {
        deadline.cancel();
      }
      _deadlines.clear();
    });
    return const <String, ProjectPruneRun>{};
  }

  /// O prazo de cada limpeza em andamento, contado do último sinal recebido.
  final Map<String, Timer> _deadlines = <String, Timer>{};

  static String keyOf(String hostKey, String project) => '$hostKey/$project';

  void applyPayload(Map<String, dynamic> data) {
    final run = ProjectPruneRun.tryFromJson(data);
    if (run != null) _put(run);
  }

  /// A resposta do pedido. O SSE pode ter chegado antes dela, já com o fim.
  void accept(ProjectPruneRun run) {
    if (state[keyOf(run.hostKey, run.project)]?.runId != run.runId) _put(run);
  }

  void _put(ProjectPruneRun run) {
    final key = keyOf(run.hostKey, run.project);
    _deadlines.remove(key)?.cancel();
    if (run.isRunning) {
      _deadlines[key] = Timer(projectPruneSilence, () => _lose(key));
    }
    state = Map<String, ProjectPruneRun>.unmodifiable(<String, ProjectPruneRun>{
      ...state,
      keyOf(run.hostKey, run.project): run,
    });
  }

  void _lose(String key) {
    _deadlines.remove(key);
    final run = state[key];
    if (run == null || !run.isRunning) return;
    state = Map<String, ProjectPruneRun>.unmodifiable(<String, ProjectPruneRun>{
      ...state,
      key: run.asLost(),
    });
  }

  void _forgetProgress() {
    if (!state.values.any((run) => run.isRunning)) return;
    state = Map<String, ProjectPruneRun>.unmodifiable(<String, ProjectPruneRun>{
      for (final entry in state.entries)
        entry.key: entry.value.isRunning ? entry.value.asLost() : entry.value,
    });
  }
}

final projectPrunesProvider =
    NotifierProvider<ProjectPrunesNotifier, Map<String, ProjectPruneRun>>(
      ProjectPrunesNotifier.new,
    );
