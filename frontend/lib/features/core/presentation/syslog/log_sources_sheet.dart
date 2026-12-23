import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/models/log_models.dart';
import 'package:netmonitor_app/features/core/providers/logs_provider.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

Future<void> showLogSourcesSheet(BuildContext context, WidgetRef ref) async {
  await ref.read(logsProvider.notifier).fetchSources();
  if (!context.mounted) return;

  await showAdaptiveFormSheet<void>(
    context: context,
    title: 'Origens de Syslog',
    subtitle:
        'Vincule IPs ou hostnames desconhecidos aos dispositivos cadastrados.',
    maxWidth: 680,
    builder: (_) => const _LogSourcesSheetBody(),
  );
}

class _LogSourcesSheetBody extends ConsumerWidget {
  const _LogSourcesSheetBody();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final logs = ref.watch(logsProvider);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (logs.sourcesError != null) ...<Widget>[
          InlineErrorPanel(
            message: logs.sourcesError!,
            onRetry: ref.read(logsProvider.notifier).fetchSources,
          ),
          const SizedBox(height: 10),
        ],
        if (logs.metrics.hasLoss) ...<Widget>[
          _IngestLossPanel(metrics: logs.metrics),
          const SizedBox(height: 10),
        ],
        if (logs.sources.isEmpty && logs.sourcesError == null)
          const EmptyStateView(
            title: 'Nenhuma origem recebida ainda',
            description:
                'Configure o envio de syslog em um equipamento para visualizar aqui.',
            icon: Icons.router_outlined,
          ),
        // A lista muda de ordem a cada mensagem: sem a chave, o seletor de uma
        // origem apareceria com o dispositivo de outra.
        for (final src in logs.sources) ...<Widget>[
          _LogSourceCard(
            key: ValueKey<String>('log-source-${src.bindKey}'),
            source: src,
          ),
          const SizedBox(height: 10),
        ],
      ],
    );
  }
}

/// Mensagens que chegaram e não foram gravadas desde que a central iniciou.
class _IngestLossPanel extends StatelessWidget {
  const _IngestLossPanel({required this.metrics});

  final LogIngestMetrics metrics;

  @override
  Widget build(BuildContext context) {
    return NestedPanel(
      tone: SemanticTone.warning,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Text(
            'Mensagens perdidas desde o último início '
            '(de ${formatInteger(metrics.received)} recebidas)',
            style: const TextStyle(fontWeight: FontWeight.w700),
          ),
          if (metrics.droppedRateLimit > 0)
            Text(
              '${formatInteger(metrics.droppedRateLimit)} acima do limite por '
              'origem: reduza o nível de log do equipamento que mais envia.',
            ),
          if (metrics.droppedQueueFull > 0)
            Text(
              '${formatInteger(metrics.droppedQueueFull)} porque o banco de '
              'logs não acompanhou: confira o disco e o PostgreSQL.',
            ),
        ],
      ),
    );
  }
}

class _LogSourceCard extends ConsumerStatefulWidget {
  const _LogSourceCard({super.key, required this.source});

  final LogSourceEntry source;

  @override
  ConsumerState<_LogSourceCard> createState() => _LogSourceCardState();
}

class _LogSourceCardState extends ConsumerState<_LogSourceCard> {
  bool _saving = false;
  String? _error;

  /// Muda a cada tentativa: o seletor volta ao vínculo que a central confirmou.
  int _attempt = 0;

  (String, SemanticTone) get _kind => switch (widget.source.kind) {
    'device' => ('Vinculada', SemanticTone.success),
    'network' => ('Rede conhecida, sem dispositivo', SemanticTone.info),
    'ambiguous' => ('IP em mais de um dispositivo', SemanticTone.caution),
    _ => ('Desconhecida: descartando', SemanticTone.warning),
  };

  Future<void> _bind(int? deviceId) async {
    setState(() {
      _saving = true;
      _error = null;
    });
    String? error;
    try {
      await ref
          .read(logsProvider.notifier)
          .bindSource(widget.source.bindKey, deviceId);
    } catch (err) {
      error = describeError(err);
    }
    if (!mounted) return;
    setState(() {
      _saving = false;
      _error = error;
      _attempt++;
    });
  }

  @override
  Widget build(BuildContext context) {
    final src = widget.source;
    final devices = ref.watch(monitorsProvider).devices;
    final canWrite = ref.watch(authProvider).canWrite;
    final (kindLabel, kindTone) = _kind;
    final hostname = src.hostname;

    return NestedPanel(
      tone: src.kind == 'unknown' ? SemanticTone.warning : null,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Wrap(
            spacing: 8,
            runSpacing: 4,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: <Widget>[
              Text(
                hostname != null && hostname.isNotEmpty
                    ? '$hostname (${src.sourceIp})'
                    : src.sourceIp,
                style: const TextStyle(
                  fontFamily: 'monospace',
                  fontWeight: FontWeight.w700,
                ),
              ),
              SemanticChip(label: kindLabel, tone: kindTone, compact: true),
              if (src.masked)
                const SemanticChip(
                  label: 'IP trocado pelo Docker',
                  tone: SemanticTone.caution,
                  compact: true,
                ),
              if (src.droppedCount > 0)
                SemanticChip(
                  label: countNoun(
                    src.droppedCount,
                    'descartada',
                    'descartadas',
                  ),
                  tone: SemanticTone.error,
                  compact: true,
                ),
            ],
          ),
          if (src.candidateNames.isNotEmpty) ...<Widget>[
            const SizedBox(height: 6),
            Text(
              'Este IP está em ${src.candidateNames.join(', ')}. '
              'Escolha de qual deles vêm os logs.',
              style: context.textTheme.bodySmall,
            ),
          ],
          if (src.lastMessage != null &&
              src.lastMessage!.isNotEmpty) ...<Widget>[
            const SizedBox(height: 6),
            Text(
              src.lastMessage!,
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
              style: context.textTheme.bodySmall?.copyWith(
                fontFamily: 'monospace',
              ),
            ),
          ],
          if (src.cannotBind) ...<Widget>[
            const SizedBox(height: 8),
            Text(
              'Todos os equipamentos sem nome no syslog chegam por este '
              'endereço, então não dá para vinculá-lo a um só. Ligue o envio do '
              'nome no equipamento (no RouterOS, bsd-syslog=yes) ou use '
              'network_mode: host no compose.',
              style: context.textTheme.bodySmall,
            ),
          ] else if (canWrite) ...<Widget>[
            const SizedBox(height: 10),
            AppDropdownFormField<int?>(
              key: ValueKey<String>('bind-${src.deviceId}-$_attempt'),
              initialValue: devices.any((d) => d.id == src.deviceId)
                  ? src.deviceId
                  : null,
              decoration: const InputDecoration(
                labelText: 'Vincular ao dispositivo',
                isDense: true,
              ),
              items: <DropdownMenuItem<int?>>[
                const DropdownMenuItem<int?>(
                  value: null,
                  child: Text('Sem vínculo', overflow: TextOverflow.ellipsis),
                ),
                for (final d in devices)
                  DropdownMenuItem<int?>(
                    value: d.id,
                    child: Text(d.name, overflow: TextOverflow.ellipsis),
                  ),
              ],
              onChanged: _saving ? null : _bind,
            ),
          ],
          if (_error != null) ...<Widget>[
            const SizedBox(height: 8),
            Text(
              _error!,
              style: context.textTheme.bodySmall?.copyWith(
                color: context.colorScheme.error,
                fontWeight: FontWeight.w600,
              ),
            ),
          ],
        ],
      ),
    );
  }
}
