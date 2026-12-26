import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/providers/ci_runners_provider.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_instance_row.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Abre o diálogo / bottom sheet de histórico de execuções efêmeras do pool.
Future<void> showRunnerHistoryDialog(
  BuildContext context, {
  required RunnerPoolView pool,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Histórico · ${pool.name}',
    subtitle: 'Últimas execuções efêmeras deste pool',
    maxWidth: 680,
    builder: (_) => RunnerHistoryBody(poolId: pool.id),
  );
}

/// Corpo paginado do histórico de runners de um pool.
class RunnerHistoryBody extends ConsumerStatefulWidget {
  const RunnerHistoryBody({super.key, required this.poolId});

  final int poolId;

  @override
  ConsumerState<RunnerHistoryBody> createState() => _RunnerHistoryBodyState();
}

class _RunnerHistoryBodyState extends ConsumerState<RunnerHistoryBody> {
  RunnerHistoryPage? _page;
  int _currentPage = 1;
  bool _loading = true;
  String? _error;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(_load);
  }

  Future<void> _load() async {
    setState(() {
      _loading = true;
      _error = null;
    });
    try {
      final result = await ref
          .read(ciRunnersProvider.notifier)
          .fetchHistory(widget.poolId, page: _currentPage, perPage: 20);
      if (!mounted) return;
      setState(() {
        _page = result;
        _loading = false;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _loading = false;
        _error = describeError(
          err,
          fallback: 'Não foi possível carregar o histórico.',
        );
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    if (_loading && _page == null) {
      return const LoadingStateView(message: 'Carregando histórico...');
    }
    if (_error != null) {
      return ErrorStateView(message: _error!, onRetry: _load);
    }
    final items = _page?.items ?? const <RunnerView>[];
    if (items.isEmpty) {
      return const EmptyStateView(
        title: 'Nenhuma execução registrada ainda',
        description:
            'Cada runner efêmero aparece aqui após iniciar ou concluir.',
      );
    }
    final total = _page?.total ?? items.length;
    final hasNext = _currentPage * 20 < total;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        for (final runner in items) ...<Widget>[
          RunnerInstanceRow(runner: runner, canAdmin: false),
          const SizedBox(height: 6),
        ],
        const SizedBox(height: 8),
        Row(
          mainAxisAlignment: MainAxisAlignment.spaceBetween,
          children: <Widget>[
            Text(
              'Total: ${countNoun(total, 'registro')}',
              style: context.textTheme.bodySmall?.copyWith(
                color: context.colorScheme.onSurfaceVariant,
              ),
            ),
            Row(
              children: <Widget>[
                OutlinedButton(
                  onPressed: _currentPage > 1 && !_loading
                      ? () {
                          _currentPage--;
                          _load();
                        }
                      : null,
                  child: const Text('Anterior'),
                ),
                const SizedBox(width: 8),
                OutlinedButton(
                  onPressed: hasNext && !_loading
                      ? () {
                          _currentPage++;
                          _load();
                        }
                      : null,
                  child: const Text('Próxima'),
                ),
              ],
            ),
          ],
        ),
      ],
    );
  }
}
