import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/network/models/link_test_models.dart';
import 'package:netmonitor_app/features/network/providers/link_tests_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

String linkTestKindLabel(String kind) => switch (kind.trim().toLowerCase()) {
  'link' => 'Enlace',
  'server' => 'Servidor',
  'end_to_end' => 'Ponta a ponta',
  'path' => 'Caminho',
  _ => kind,
};

String linkTestDirectionLabel(String direction) =>
    switch (direction.trim().toLowerCase()) {
      'both' => 'Ida e volta',
      'forward' => 'Somente ida',
      'reverse' => 'Somente volta',
      _ => direction,
    };

String linkTestStatusLabel(String status) =>
    switch (status.trim().toLowerCase()) {
      'completed' || 'succeeded' => 'Concluído',
      'running' => 'Em execução',
      'preparing' => 'Preparando',
      'queued' || 'pending' => 'Na fila',
      'partial' => 'Parcial',
      'skipped' => 'Não medido',
      'failed' || 'error' => 'Falhou',
      'cancelled' || 'canceled' => 'Cancelado',
      _ => status,
    };

StatusIndicator buildLinkTestStatus(String status, {bool compact = true}) {
  final normalized = status.trim().toLowerCase();
  return switch (normalized) {
    'completed' || 'succeeded' => StatusIndicator(
      label: 'Concluído',
      tone: SemanticTone.success,
      compact: compact,
    ),
    'running' => StatusIndicator(
      label: 'Em execução',
      tone: SemanticTone.info,
      compact: compact,
    ),
    'preparing' => StatusIndicator(
      label: 'Preparando',
      tone: SemanticTone.info,
      compact: compact,
    ),
    'queued' || 'pending' => StatusIndicator(
      label: 'Na fila',
      tone: SemanticTone.secondary,
      compact: compact,
    ),
    'partial' => StatusIndicator(
      label: 'Parcial',
      tone: SemanticTone.warning,
      compact: compact,
    ),
    'failed' || 'error' => StatusIndicator(
      label: 'Falhou',
      tone: SemanticTone.error,
      compact: compact,
    ),
    'cancelled' || 'canceled' => StatusIndicator(
      label: 'Cancelado',
      tone: SemanticTone.warning,
      compact: compact,
    ),
    _ => StatusIndicator.fromStatus(status, compact: compact),
  };
}

/// O aviso de quem vai medir: o teste compete com o uso normal da rede.
const String linkTestLoadWarning =
    'O teste ocupa toda a banda do enlace enquanto mede: quem usa a rede pode '
    'sentir lentidão. Prefira um horário de pouco uso ou defina um limite.';

SemanticTone linkTestTone(String status) => switch (status
    .trim()
    .toLowerCase()) {
  'completed' || 'succeeded' => SemanticTone.success,
  'failed' || 'error' => SemanticTone.error,
  'partial' || 'cancelled' || 'canceled' || 'skipped' => SemanticTone.warning,
  _ => SemanticTone.info,
};

class FocusedLinkTestCard extends StatefulWidget {
  const FocusedLinkTestCard({
    super.key,
    required this.test,
    required this.state,
    required this.canWrite,
    required this.onClose,
    required this.onCancel,
    this.cancelling = false,
  });

  final LinkTestModel test;
  final LinkTestsState state;
  final bool canWrite;
  final VoidCallback onClose;
  final VoidCallback onCancel;

  /// O pedido de cancelamento está a caminho.
  final bool cancelling;

  @override
  State<FocusedLinkTestCard> createState() => _FocusedLinkTestCardState();
}

class _FocusedLinkTestCardState extends State<FocusedLinkTestCard> {
  /// O trecho que o operador escolheu ver; sem escolha, o que está medindo.
  int? _legSeq;

  @override
  void didUpdateWidget(covariant FocusedLinkTestCard oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.test.id != widget.test.id) _legSeq = null;
  }

  LinkTestLegModel? _shownLeg() {
    final legs = widget.test.legs;
    bool hasSamples(LinkTestLegModel leg) =>
        widget.state
            .samplesFor(widget.test.id, leg.seq, 'forward')
            .isNotEmpty ||
        widget.state.samplesFor(widget.test.id, leg.seq, 'reverse').isNotEmpty;
    return legs.where((l) => l.seq == _legSeq).firstOrNull ??
        legs.where((l) => l.status == 'running').firstOrNull ??
        legs.where(hasSamples).firstOrNull ??
        legs.firstOrNull;
  }

  /// A frase do trecho: o erro, a etapa que falhou ou a etapa em andamento.
  static String? _legNote(LinkTestLegModel leg) {
    if (leg.error != null) return humanizeLinkTestText(leg.error!);
    final failed = leg.stages
        .where((s) => s.status == 'failed' && s.message != null)
        .firstOrNull;
    if (failed != null) return humanizeLinkTestText(failed.message!);
    final running = leg.stages.where((s) => s.status == 'running').firstOrNull;
    return running == null ? null : humanizeLinkTestText(running.label);
  }

  @override
  Widget build(BuildContext context) {
    final test = widget.test;
    final state = widget.state;
    final shownLeg = _shownLeg();
    final fwdSamples = shownLeg != null
        ? state.samplesFor(test.id, shownLeg.seq, 'forward')
        : const <LinkTestSampleModel>[];
    final revSamples = shownLeg != null
        ? state.samplesFor(test.id, shownLeg.seq, 'reverse')
        : const <LinkTestSampleModel>[];
    final healthSamples = shownLeg != null
        ? state.healthFor(test.id, shownLeg.seq)
        : const <LinkTestHealthSampleModel>[];

    final fwdPts = fwdSamples
        .map((s) => MetricSeriesPoint(x: s.tMs / 1000.0, y: s.bps))
        .toList(growable: false);
    final revPts = revSamples
        .map((s) => MetricSeriesPoint(x: s.tMs / 1000.0, y: s.bps))
        .toList(growable: false);
    final cpuByDevice = <int, List<MetricSeriesPoint>>{};
    for (final h in healthSamples) {
      if (h.cpu == null) continue;
      (cpuByDevice[h.deviceId] ??= <MetricSeriesPoint>[]).add(
        MetricSeriesPoint(x: h.atMs / 1000.0, y: h.cpu!),
      );
    }
    String endpointName(int deviceId) =>
        <LinkTestEndpointModel>[
          ?shownLeg?.a,
          ?shownLeg?.b,
        ].where((p) => p.deviceId == deviceId).firstOrNull?.name ??
        'Equipamento #$deviceId';
    const cpuTones = <SemanticTone>[SemanticTone.warning, SemanticTone.primary];

    return SectionCard(
      title: 'Teste #${test.id} · ${test.title}',
      subtitle:
          '${linkTestKindLabel(test.kind)} · ${linkTestDirectionLabel(test.spec.direction)} · ${test.spec.durationS}s (${countNoun(test.spec.streams, 'fluxo', 'fluxos')})',
      icon: Icons.speed,
      iconTone: linkTestTone(test.status),
      trailing: IconButton(
        tooltip: 'Fechar painel',
        icon: const Icon(Icons.close),
        onPressed: widget.onClose,
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Wrap(
            spacing: 8,
            runSpacing: 8,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: <Widget>[
              buildLinkTestStatus(test.status),
              if (test.isActive && widget.canWrite)
                OutlinedButton.icon(
                  onPressed: widget.cancelling ? null : widget.onCancel,
                  icon: const Icon(Icons.stop, size: 16),
                  label: Text(widget.cancelling ? 'Cancelando...' : 'Cancelar'),
                ),
            ],
          ),
          const SizedBox(height: 10),
          SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            child: Row(
              children: test.legs
                  .map((leg) {
                    final isBottleneck =
                        test.summary?.bottleneckLegSeq == leg.seq;
                    return Padding(
                      padding: const EdgeInsets.only(right: 10),
                      child: NestedPanel(
                        tone: isBottleneck
                            ? SemanticTone.warning
                            : linkTestTone(leg.status),
                        padding: const EdgeInsets.all(10),
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: <Widget>[
                            Row(
                              mainAxisSize: MainAxisSize.min,
                              children: <Widget>[
                                Text(
                                  leg.a.name,
                                  style: context.textTheme.labelLarge?.copyWith(
                                    fontWeight: FontWeight.w800,
                                  ),
                                ),
                                const Padding(
                                  padding: EdgeInsets.symmetric(horizontal: 6),
                                  child: Icon(
                                    Icons.arrow_forward_rounded,
                                    size: 15,
                                  ),
                                ),
                                Text(
                                  leg.b.name,
                                  style: context.textTheme.labelLarge?.copyWith(
                                    fontWeight: FontWeight.w800,
                                  ),
                                ),
                              ],
                            ),
                            const SizedBox(height: 4),
                            if (test.legs.length > 1) ...<Widget>[
                              buildLinkTestStatus(leg.status),
                              const SizedBox(height: 4),
                            ],
                            Text(
                              'Ida: ${formatBps(leg.forwardBps)} · Volta: ${formatBps(leg.reverseBps)}'
                              '${leg.engine != null ? ' · ${leg.engine}' : ''}',
                              style: context.textTheme.bodySmall,
                            ),
                            if (_legNote(leg) case final note?)
                              Padding(
                                padding: const EdgeInsets.only(top: 4),
                                child: ConstrainedBox(
                                  constraints: const BoxConstraints(
                                    maxWidth: 260,
                                  ),
                                  child: Text(
                                    note,
                                    style: context.textTheme.bodySmall
                                        ?.copyWith(fontWeight: FontWeight.w600),
                                  ),
                                ),
                              ),
                            if (test.legs.length > 1)
                              TextButton(
                                onPressed: leg.seq == shownLeg?.seq
                                    ? null
                                    : () => setState(() => _legSeq = leg.seq),
                                child: Text(
                                  leg.seq == shownLeg?.seq
                                      ? 'No gráfico'
                                      : 'Ver no gráfico',
                                ),
                              ),
                            if (isBottleneck)
                              const Padding(
                                padding: EdgeInsets.only(top: 4),
                                child: SemanticChip(
                                  label: 'Gargalo do caminho',
                                  tone: SemanticTone.warning,
                                  compact: true,
                                ),
                              ),
                          ],
                        ),
                      ),
                    );
                  })
                  .toList(growable: false),
            ),
          ),
          if (fwdPts.isNotEmpty || revPts.isNotEmpty) ...<Widget>[
            const SizedBox(height: 12),
            Text(
              '${shownLeg!.status == 'running' ? 'Medindo ' : ''}'
              '${shownLeg.a.name} -> ${shownLeg.b.name}',
              style: context.textTheme.labelLarge?.copyWith(
                fontWeight: FontWeight.w700,
              ),
            ),
            const SizedBox(height: 4),
            const Wrap(
              spacing: 6,
              children: <Widget>[
                SemanticChip(
                  label: 'Ida',
                  tone: SemanticTone.success,
                  compact: true,
                ),
                SemanticChip(
                  label: 'Volta',
                  tone: SemanticTone.info,
                  compact: true,
                ),
              ],
            ),
            const SizedBox(height: 6),
            MetricLineChart(
              height: 180,
              yFormatter: (v) => formatBps(v),
              xFormatter: (v) => '${v.round()}s',
              series: <MetricLineSeries>[
                MetricLineSeries(
                  name: 'Ida',
                  points: fwdPts,
                  tone: SemanticTone.success,
                ),
                MetricLineSeries(
                  name: 'Volta',
                  points: revPts,
                  tone: SemanticTone.info,
                ),
              ],
            ),
          ],
          if (cpuByDevice.isNotEmpty) ...<Widget>[
            const SizedBox(height: 10),
            Text(
              'Saúde das pontas durante a medição (CPU %)',
              style: context.textTheme.labelMedium,
            ),
            const SizedBox(height: 4),
            Wrap(
              spacing: 6,
              children: <Widget>[
                for (final (i, id) in cpuByDevice.keys.indexed)
                  SemanticChip(
                    label: endpointName(id),
                    tone: cpuTones[i % cpuTones.length],
                    compact: true,
                  ),
              ],
            ),
            const SizedBox(height: 6),
            MetricLineChart(
              height: 110,
              minY: 0,
              maxY: 100,
              yFormatter: (v) => formatPercent(v, digits: 0),
              xFormatter: (v) => '${v.round()}s',
              series: <MetricLineSeries>[
                for (final (i, entry) in cpuByDevice.entries.indexed)
                  MetricLineSeries(
                    name: endpointName(entry.key),
                    points: entry.value,
                    tone: cpuTones[i % cpuTones.length],
                    showArea: false,
                  ),
              ],
            ),
          ],
          if (test.error != null) ...<Widget>[
            const SizedBox(height: 8),
            NestedPanel(
              tone: SemanticTone.error,
              child: Text(humanizeLinkTestText(test.error!)),
            ),
          ],
        ],
      ),
    );
  }
}

class LinkTestComparisonCard extends StatelessWidget {
  const LinkTestComparisonCard({
    super.key,
    required this.a,
    required this.b,
    required this.onClear,
  });

  final LinkTestModel a;
  final LinkTestModel b;
  final VoidCallback onClear;

  @override
  Widget build(BuildContext context) {
    return NestedPanel(
      tone: SemanticTone.primary,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Row(
            children: <Widget>[
              Expanded(
                child: Text(
                  'Comparação: #${a.id} vs #${b.id}',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: context.textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w800,
                  ),
                ),
              ),
              IconButton(
                visualDensity: VisualDensity.compact,
                tooltip: 'Fechar comparação',
                onPressed: onClear,
                icon: const Icon(Icons.close, size: 18),
              ),
            ],
          ),
          KeyValueRow(
            label: 'Ida mínima',
            value:
                '${formatBps(a.summary?.minForwardBps)}  vs  ${formatBps(b.summary?.minForwardBps)}',
          ),
          KeyValueRow(
            label: 'Volta mínima',
            value:
                '${formatBps(a.summary?.minReverseBps)}  vs  ${formatBps(b.summary?.minReverseBps)}',
          ),
        ],
      ),
    );
  }
}
