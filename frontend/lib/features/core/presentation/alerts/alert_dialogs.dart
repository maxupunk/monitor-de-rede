import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/models/alert_models.dart';
import 'package:netmonitor_app/features/core/presentation/alerts/alert_presentation.dart';
import 'package:netmonitor_app/features/core/providers/alerts_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

export 'package:netmonitor_app/features/core/presentation/alerts/alert_rule_form_sheet.dart';

/// Teto da duração personalizada do silêncio: 30 dias.
const int _maxSilenceMinutes = 30 * 24 * 60;

const List<(int, String)> _silencePresets = <(int, String)>[
  (15, '15 min'),
  (30, '30 min'),
  (60, '1 hora'),
  (120, '2 horas'),
  (240, '4 horas'),
  (480, '8 horas'),
  (1440, '24 horas'),
];

/// Diálogo / BottomSheet para silenciar um alerta (`AlertSilenceDialog`).
Future<bool> showAlertSilenceSheet({
  required BuildContext context,
  required WidgetRef ref,
  required AlertEvent alert,
}) async {
  final result = await showAdaptiveFormSheet<bool>(
    context: context,
    title: alert.mutedUntil(DateTime.now()) == null
        ? 'Silenciar alerta'
        : 'Alterar silêncio',
    subtitle: alert.title,
    builder: (_) => _AlertSilenceSheetBody(
      alertId: alert.id,
      mutedUntil: alert.mutedUntil(DateTime.now()),
    ),
  );
  return result == true;
}

class _AlertSilenceSheetBody extends ConsumerStatefulWidget {
  const _AlertSilenceSheetBody({required this.alertId, this.mutedUntil});

  final int alertId;
  final DateTime? mutedUntil;

  @override
  ConsumerState<_AlertSilenceSheetBody> createState() =>
      _AlertSilenceSheetBodyState();
}

class _AlertSilenceSheetBodyState
    extends ConsumerState<_AlertSilenceSheetBody> {
  int? _selectedMinutes = 60;
  final TextEditingController _customCtrl = TextEditingController(text: '60');
  bool _saving = false;
  String? _error;

  @override
  void dispose() {
    _customCtrl.dispose();
    super.dispose();
  }

  Future<void> _submit() async {
    if (_saving) return;
    final mins = _selectedMinutes;
    if (mins == null) {
      setState(
        () => _error = 'Informe os minutos, de 1 a $_maxSilenceMinutes.',
      );
      return;
    }
    await _run(
      (alerts) => alerts.silenceAlert(widget.alertId, mins),
      fallback: 'Erro ao silenciar o alerta.',
    );
  }

  Future<void> _run(
    Future<bool> Function(AlertsNotifier alerts) action, {
    required String fallback,
  }) async {
    if (_saving) return;
    setState(() {
      _saving = true;
      _error = null;
    });
    final ok = await action(ref.read(alertsProvider.notifier));
    if (!mounted) return;
    if (ok) {
      Navigator.of(context).pop(true);
    } else {
      setState(() {
        _saving = false;
        _error = ref.read(alertsProvider).error ?? fallback;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (_error != null) ...<Widget>[
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
          const SizedBox(height: 12),
        ],
        Text(
          'As notificações deste alerta param pelo tempo escolhido e voltam '
          'sozinhas depois. O alerta continua aberto na lista, e outros alertas '
          'seguem avisando.',
          style: context.textTheme.bodyMedium,
        ),
        if (widget.mutedUntil != null) ...<Widget>[
          const SizedBox(height: 8),
          Text(
            'Silenciado até ${formatShortDateTime(widget.mutedUntil)}. O novo '
            'tempo conta a partir de agora.',
            style: context.textTheme.bodyMedium,
          ),
          const SizedBox(height: 8),
          OutlinedButton.icon(
            onPressed: _saving
                ? null
                : () => _run(
                    (alerts) => alerts.unsilenceAlert(widget.alertId),
                    fallback: 'Erro ao remover o silêncio.',
                  ),
            icon: const Icon(Icons.notifications_active_outlined),
            label: const Text('Voltar a avisar agora'),
          ),
        ],
        const SizedBox(height: 12),
        Wrap(
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            for (final (mins, label) in _silencePresets)
              ChoiceChip(
                selected: _selectedMinutes == mins,
                label: Text(label),
                onSelected: (_) {
                  setState(() {
                    _selectedMinutes = mins;
                    _customCtrl.text = '$mins';
                  });
                },
              ),
          ],
        ),
        const SizedBox(height: 14),
        TextField(
          controller: _customCtrl,
          keyboardType: TextInputType.number,
          decoration: const InputDecoration(
            labelText: 'Duração personalizada (minutos)',
            prefixIcon: Icon(Icons.timer_outlined),
          ),
          onChanged: (v) {
            final parsed = int.tryParse(v.trim());
            setState(
              () => _selectedMinutes =
                  parsed != null && parsed > 0 && parsed <= _maxSilenceMinutes
                  ? parsed
                  : null,
            );
          },
        ),
        const SizedBox(height: 18),
        FilledButton.icon(
          onPressed: _saving ? null : _submit,
          icon: _saving
              ? const SizedBox(
                  width: 18,
                  height: 18,
                  child: CircularProgressIndicator(strokeWidth: 2),
                )
              : const Icon(Icons.notifications_off_outlined),
          label: const Text('Silenciar'),
        ),
      ],
    );
  }
}

/// Diálogo de Correlação & Análise de Causa Raiz (`AlertCorrelationDialog`).
Future<void> showAlertCorrelationSheet({
  required BuildContext context,
  required WidgetRef ref,
  required AlertEvent alert,
}) async {
  // Criado no primeiro build da folha: uma falha antes disso não teria quem a
  // recebesse.
  Future<AlertCorrelation>? future;
  await showAdaptiveFormSheet<void>(
    context: context,
    title: 'Correlação e Causa Raiz',
    subtitle: alert.title,
    maxWidth: 640,
    builder: (sheetCtx) {
      return FutureBuilder<AlertCorrelation?>(
        future: future ??= ref
            .read(alertsProvider.notifier)
            .fetchCorrelation(alert.id),
        builder: (context, snapshot) {
          if (snapshot.connectionState == ConnectionState.waiting) {
            return const LoadingStateView(
              message: 'Analisando cadeia de dependência...',
            );
          }
          if (snapshot.hasError) {
            return ErrorStateView(message: describeError(snapshot.error));
          }
          final data = snapshot.data;
          if (data == null) {
            return const EmptyStateView(
              title: 'Sem correlação disponível',
              description:
                  'Não foram encontrados incidentes correlacionados nesta janela.',
              icon: Icons.hub_outlined,
            );
          }
          final confidencePct = data.confidence <= 1.0
              ? data.confidence * 100
              : data.confidence;

          return Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              NestedPanel(
                tone: SemanticTone.info,
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Wrap(
                      spacing: 8,
                      runSpacing: 6,
                      children: <Widget>[
                        SemanticChip(
                          label: data.causalCategoryLabel,
                          tone: SemanticTone.primary,
                          compact: true,
                        ),
                        SemanticChip(
                          label:
                              'Confiança ${formatPercent(confidencePct, digits: 0)}',
                          tone: SemanticTone.info,
                          compact: true,
                        ),
                        SemanticChip(
                          label: countNoun(
                            data.impactedDevicesCount,
                            'dispositivo impactado',
                            'dispositivos impactados',
                          ),
                          tone: SemanticTone.warning,
                          compact: true,
                        ),
                      ],
                    ),
                    const SizedBox(height: 10),
                    Text(data.explanation, style: context.textTheme.bodyMedium),
                    if (data.primaryCauseTitle != null) ...<Widget>[
                      const SizedBox(height: 8),
                      Text(
                        'Causa primária: ${data.primaryCauseTitle}',
                        style: context.textTheme.labelLarge?.copyWith(
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                    ],
                  ],
                ),
              ),
              if (data.dependencyChain.isNotEmpty) ...<Widget>[
                const SizedBox(height: 14),
                Text(
                  'Cadeia topológica',
                  style: context.textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w700,
                  ),
                ),
                const SizedBox(height: 8),
                for (final node in data.dependencyChain)
                  ListTile(
                    dense: true,
                    contentPadding: EdgeInsets.zero,
                    leading: Icon(
                      node['isRootCause'] == true
                          ? Icons.error_outline
                          : Icons.router_outlined,
                      color: node['isRootCause'] == true
                          ? context.colorScheme.error
                          : context.colorScheme.primary,
                    ),
                    title: Text((node['name'] ?? '').toString()),
                    subtitle: Text(
                      (node['ipAddress'] ?? node['type'] ?? '').toString(),
                    ),
                    trailing: node['isRootCause'] == true
                        ? const SemanticChip(
                            label: 'Causa raiz',
                            tone: SemanticTone.error,
                            compact: true,
                          )
                        : null,
                  ),
              ],
              if (data.relatedEvents.isNotEmpty) ...<Widget>[
                const SizedBox(height: 14),
                Text(
                  'Eventos relacionados (${data.relatedEvents.length})',
                  style: context.textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w700,
                  ),
                ),
                const SizedBox(height: 6),
                for (final ev in data.relatedEvents)
                  ListTile(
                    dense: true,
                    contentPadding: EdgeInsets.zero,
                    title: Text((ev['title'] ?? '').toString()),
                    subtitle: Text(
                      (ev['message'] ?? '').toString(),
                      maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                    ),
                    trailing: _statusChip((ev['status'] ?? '').toString()),
                  ),
              ],
            ],
          );
        },
      );
    },
  );
}

Widget _statusChip(String status) {
  final (label, tone) = alertStatusPresentation(status);
  return SemanticChip(label: label, tone: tone, compact: true);
}

/// Catálogo de templates de regras (`AlertRuleCatalogDialog`).
Future<void> showAlertRuleCatalogSheet({
  required BuildContext context,
  required WidgetRef ref,
  int? deviceId,
  String? preselectKey,
}) async {
  final message = await showAdaptiveFormSheet<String>(
    context: context,
    title: 'Catálogo de regras prontas',
    subtitle: deviceId == null
        ? 'As regras escolhidas valem para todos os itens. As que já existem não são duplicadas.'
        : 'As regras escolhidas valem só para este dispositivo. As que já existem não são duplicadas.',
    maxWidth: 680,
    builder: (_) =>
        _AlertRuleCatalogBody(deviceId: deviceId, preselectKey: preselectKey),
  );
  if (message == null || !context.mounted) return;
  ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(message)));
}

class _AlertRuleCatalogBody extends ConsumerStatefulWidget {
  const _AlertRuleCatalogBody({this.deviceId, this.preselectKey});

  final int? deviceId;
  final String? preselectKey;

  @override
  ConsumerState<_AlertRuleCatalogBody> createState() =>
      _AlertRuleCatalogBodyState();
}

class _AlertRuleCatalogBodyState extends ConsumerState<_AlertRuleCatalogBody> {
  late final Set<String> _selected = <String>{
    if (widget.preselectKey?.isNotEmpty ?? false) widget.preselectKey!,
  };

  /// O catálogo guardado pode ser o de outro dispositivo: espera o desta vez.
  bool _loading = true;
  bool _applying = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) => _load());
  }

  Future<void> _load() async {
    if (!mounted) return;
    setState(() => _loading = true);
    await ref
        .read(alertsProvider.notifier)
        .fetchRuleCatalog(deviceId: widget.deviceId);
    if (!mounted) return;
    final available = ref
        .read(alertsProvider)
        .ruleTemplates
        .where((t) => !t.applied && t.applicable)
        .map((t) => t.key)
        .toSet();
    setState(() {
      _loading = false;
      _selected.retainAll(available);
    });
  }

  Future<void> _apply() async {
    if (_applying) return;
    setState(() {
      _applying = true;
      _error = null;
    });
    final res = await ref
        .read(alertsProvider.notifier)
        .applyCatalogRules(
          _selected.toList(growable: false),
          deviceId: widget.deviceId,
        );
    if (!mounted) return;
    if (!res.ok) {
      setState(() {
        _applying = false;
        _error = res.message ?? 'Não foi possível aplicar as regras.';
      });
      return;
    }
    final skipped = res.skipped == 0
        ? ''
        : ' ${countNoun(res.skipped, 'já existia', 'já existiam')} e não '
              '${res.skipped == 1 ? 'mudou' : 'mudaram'}.';
    Navigator.of(context).pop(
      '${countNoun(res.created, 'regra criada', 'regras criadas')}.$skipped',
    );
  }

  @override
  Widget build(BuildContext context) {
    final alerts = ref.watch(alertsProvider);
    final templates = alerts.ruleTemplates;
    if (_loading) {
      return const LoadingStateView(message: 'Carregando catálogo...');
    }
    if (alerts.catalogError != null && !_applying) {
      return ErrorStateView(message: alerts.catalogError!, onRetry: _load);
    }
    if (templates.isEmpty) {
      return const EmptyStateView(
        title: 'Nenhum template disponível',
        icon: Icons.rule_folder_outlined,
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Wrap(
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            OutlinedButton(
              onPressed: () => setState(() {
                for (final t in templates) {
                  if (t.recommended && !t.applied && t.applicable) {
                    _selected.add(t.key);
                  }
                }
              }),
              child: const Text('Selecionar recomendadas'),
            ),
            TextButton(
              onPressed: _selected.isEmpty
                  ? null
                  : () => setState(_selected.clear),
              child: const Text('Limpar seleção'),
            ),
          ],
        ),
        const SizedBox(height: 10),
        for (final tmpl in templates) ...<Widget>[
          CheckboxListTile(
            contentPadding: EdgeInsets.zero,
            value: tmpl.applied || _selected.contains(tmpl.key),
            onChanged: tmpl.applied || !tmpl.applicable || _applying
                ? null
                : (v) => setState(() {
                    if (v == true) {
                      _selected.add(tmpl.key);
                    } else {
                      _selected.remove(tmpl.key);
                    }
                  }),
            title: Wrap(
              spacing: 6,
              runSpacing: 4,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: <Widget>[
                Text(
                  tmpl.name,
                  style: const TextStyle(fontWeight: FontWeight.w700),
                ),
                if (tmpl.recommended)
                  const SemanticChip(
                    label: 'Recomendada',
                    tone: SemanticTone.primary,
                    compact: true,
                  ),
                if (tmpl.applied)
                  const SemanticChip(
                    label: 'Já configurada',
                    tone: SemanticTone.success,
                    compact: true,
                  ),
                if (!tmpl.applied && !tmpl.applicable)
                  const SemanticChip(
                    label: 'Não se aplica aqui',
                    tone: SemanticTone.warning,
                    compact: true,
                  ),
              ],
            ),
            subtitle: Text(
              '${alerts.ruleCategories[tmpl.category] ?? tmpl.category} · ${tmpl.description}',
            ),
          ),
          const Divider(height: 1),
        ],
        const SizedBox(height: 16),
        if (_error != null) ...<Widget>[
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
          const SizedBox(height: 12),
        ],
        FilledButton.icon(
          onPressed: _selected.isEmpty || _applying ? null : _apply,
          icon: _applying
              ? const SizedBox(
                  width: 18,
                  height: 18,
                  child: CircularProgressIndicator(strokeWidth: 2),
                )
              : const Icon(Icons.playlist_add_check),
          label: Text('Aplicar selecionadas (${_selected.length})'),
        ),
      ],
    );
  }
}

/// Reconhece o alerta e conta o que aconteceu. A central repete a checagem
/// antes, então pode levar alguns segundos ou voltar "resolvido".
Future<void> acknowledgeWithFeedback(
  BuildContext context,
  WidgetRef ref,
  int alertId,
) async {
  final messenger = ScaffoldMessenger.of(context);
  final res = await ref.read(alertsProvider.notifier).acknowledgeAlert(alertId);
  messenger.showSnackBar(
    SnackBar(content: Text(res.message ?? 'Alerta reconhecido.')),
  );
}

/// Botão "Reconhecer" com o próprio andamento, para não repetir o pedido.
class AcknowledgeAlertButton extends ConsumerStatefulWidget {
  const AcknowledgeAlertButton({
    super.key,
    required this.alertId,
    this.compact = false,
    this.style,
    this.onDone,
  });

  final int alertId;

  /// Só o ícone, com a dica — para listas estreitas.
  final bool compact;
  final ButtonStyle? style;

  /// Depois da resposta, com ou sem sucesso.
  final VoidCallback? onDone;

  @override
  ConsumerState<AcknowledgeAlertButton> createState() =>
      _AcknowledgeAlertButtonState();
}

class _AcknowledgeAlertButtonState
    extends ConsumerState<AcknowledgeAlertButton> {
  bool _busy = false;

  Future<void> _run() async {
    setState(() => _busy = true);
    await acknowledgeWithFeedback(context, ref, widget.alertId);
    if (!mounted) return;
    setState(() => _busy = false);
    widget.onDone?.call();
  }

  @override
  Widget build(BuildContext context) {
    final icon = _busy
        ? const SizedBox(
            width: 16,
            height: 16,
            child: CircularProgressIndicator(strokeWidth: 2),
          )
        : const Icon(Icons.done_all, size: 16);
    if (widget.compact) {
      return IconButton(
        tooltip: _busy ? 'Reconhecendo…' : 'Reconhecer',
        color: context.colorScheme.primary,
        icon: icon,
        onPressed: _busy ? null : _run,
      );
    }
    return FilledButton.tonalIcon(
      style: widget.style,
      onPressed: _busy ? null : _run,
      icon: icon,
      label: Text(
        _busy ? 'Reconhecendo…' : 'Reconhecer',
        maxLines: 1,
        overflow: TextOverflow.ellipsis,
      ),
    );
  }
}
