import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/form_validators.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/models/settings_models.dart';
import 'package:netmonitor_app/features/core/providers/history_retention_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Por quantos dias guardar o histórico por hora dos monitores e os padrões de
/// log que pararam de aparecer.
class HistoryRetentionCard extends ConsumerWidget {
  const HistoryRetentionCard({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final retention = ref.watch(historyRetentionProvider);
    return SectionCard(
      title: 'Por quanto tempo guardar o histórico',
      subtitle: 'O que passa do prazo é apagado sozinho, de hora em hora',
      icon: Icons.auto_delete_outlined,
      child: switch (retention) {
        AsyncValue<HistoryRetention>(:final value?) => _RetentionForm(
          current: value,
          canEdit: ref.watch(authProvider).isAdmin,
        ),
        AsyncValue<HistoryRetention>(:final error?) => ErrorStateView(
          message: describeError(error),
          onRetry: retention.isLoading
              ? null
              : () => ref.invalidate(historyRetentionProvider),
        ),
        _ => const LoadingStateView(message: 'Carregando prazos...'),
      },
    );
  }
}

class _RetentionForm extends ConsumerStatefulWidget {
  const _RetentionForm({required this.current, required this.canEdit});

  final HistoryRetention current;
  final bool canEdit;

  @override
  ConsumerState<_RetentionForm> createState() => _RetentionFormState();
}

class _RetentionFormState extends ConsumerState<_RetentionForm> {
  final GlobalKey<FormState> _formKey = GlobalKey<FormState>();
  late final TextEditingController _hourlyCtrl = TextEditingController(
    text: '${widget.current.monitorHourlyDays}',
  );
  late final TextEditingController _templatesCtrl = TextEditingController(
    text: '${widget.current.logTemplatesDays}',
  );
  bool _saving = false;
  String? _error;

  @override
  void dispose() {
    _hourlyCtrl.dispose();
    _templatesCtrl.dispose();
    super.dispose();
  }

  FormFieldValidator<String> _range(int min) =>
      FormValidators.compose(<FormFieldValidator<String>>[
        FormValidators.required('Informe o prazo em dias.'),
        FormValidators.integerRange(
          min,
          widget.current.maxDays,
          message: 'Use um número inteiro de $min a ${widget.current.maxDays}.',
        ),
      ]);

  /// Quando a primeira limpeza começa; nulo quando ela já roda.
  String? get _startsAt => widget.current.cleanupStartsAt == null
      ? null
      : formatDateTime(widget.current.cleanupStartsAt);

  String get _firstCleanupMessage {
    final current = widget.current;
    final doomed = <String>[
      if (current.cleanupMonitorRows > 0)
        countNoun(
          current.cleanupMonitorRows,
          'hora do histórico dos monitores',
          'horas do histórico dos monitores',
        ),
      if (current.cleanupLogTemplates > 0)
        countNoun(
          current.cleanupLogTemplates,
          'padrão de log',
          'padrões de log',
        ),
    ];
    final what = doomed.isEmpty
        ? 'Com os prazos salvos, não há nada antigo para apagar.'
        : 'Com os prazos salvos, ela vai apagar ${doomed.join(' e ')}. '
              'Para guardar, aumente o prazo antes disso.';
    return 'A primeira limpeza começa em $_startsAt; até lá nada é apagado. '
        '$what';
  }

  Future<void> _save() async {
    if (!(_formKey.currentState?.validate() ?? false)) return;
    final hourly = int.parse(_hourlyCtrl.text.trim());
    final templates = int.parse(_templatesCtrl.text.trim());
    final shorter = <String>[
      if (hourly < widget.current.monitorHourlyDays)
        'o histórico por hora dos monitores com mais de $hourly dias',
      if (templates < widget.current.logTemplatesDays)
        'os padrões de log que não aparecem há mais de $templates dias',
    ];
    if (shorter.isNotEmpty) {
      final confirmed = await showConfirmActionDialog(
        context: context,
        title: 'Apagar histórico antigo?',
        message:
            '${_startsAt == null ? 'Na próxima limpeza, em até uma hora,' : 'A partir de $_startsAt,'} '
            'o NetMonitor apaga '
            '${shorter.join(' e ')}. Não dá para recuperar depois.',
        confirmLabel: 'Salvar e apagar',
      );
      if (!confirmed || !mounted) return;
    }
    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      await ref
          .read(historyRetentionProvider.notifier)
          .save(monitorHourlyDays: hourly, logTemplatesDays: templates);
      if (!mounted) return;
      setState(() => _saving = false);
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(const SnackBar(content: Text('Prazos salvos.')));
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _saving = false;
        _error = describeError(err);
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final current = widget.current;
    final enabled = widget.canEdit && !_saving;
    return Form(
      key: _formKey,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          NestedPanel(
            tone: SemanticTone.warning,
            child: Text(
              widget.canEdit
                  ? 'O que é apagado não volta. Para guardar por mais tempo, '
                        'aumente o prazo antes de ele vencer.'
                  : 'O que é apagado não volta. Só o administrador muda estes '
                        'prazos.',
            ),
          ),
          if (current.unreadable) ...<Widget>[
            const SizedBox(height: 10),
            const NestedPanel(
              tone: SemanticTone.error,
              child: Text(
                'Não foi possível ler os prazos gravados, e nada é apagado até '
                'eles serem salvos de novo. Os campos mostram o padrão.',
              ),
            ),
          ],
          if (_startsAt != null) ...<Widget>[
            const SizedBox(height: 10),
            NestedPanel(
              tone: SemanticTone.info,
              child: Text(_firstCleanupMessage),
            ),
          ],
          const SizedBox(height: 14),
          TextFormField(
            controller: _hourlyCtrl,
            enabled: enabled,
            keyboardType: TextInputType.number,
            autovalidateMode: AutovalidateMode.onUserInteraction,
            validator: _range(current.minMonitorHourlyDays),
            decoration: InputDecoration(
              labelText: 'Histórico por hora dos monitores (dias)',
              helperText:
                  'Alimenta a disponibilidade, o mapa de calor e o padrão '
                  'normal usado nos alertas. Mínimo de '
                  '${current.minMonitorHourlyDays} dias.',
              helperMaxLines: 4,
              errorMaxLines: 3,
            ),
          ),
          const SizedBox(height: 14),
          TextFormField(
            controller: _templatesCtrl,
            enabled: enabled,
            keyboardType: TextInputType.number,
            autovalidateMode: AutovalidateMode.onUserInteraction,
            validator: _range(current.minLogTemplatesDays),
            decoration: InputDecoration(
              labelText: 'Padrões de log que pararam de aparecer (dias)',
              helperText:
                  'Conta desde a última vez que o padrão apareceu. Os que '
                  'alguém classificou e os usados por regras de alerta nunca '
                  'são apagados. Mínimo de ${current.minLogTemplatesDays} dias.',
              helperMaxLines: 5,
              errorMaxLines: 3,
            ),
          ),
          if (_error != null) ...<Widget>[
            const SizedBox(height: 12),
            NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
          ],
          if (widget.canEdit) ...<Widget>[
            const SizedBox(height: 14),
            Align(
              alignment: AlignmentDirectional.centerStart,
              child: FilledButton.icon(
                onPressed: _saving ? null : _save,
                icon: const Icon(Icons.save_outlined, size: 18),
                label: Text(_saving ? 'Salvando...' : 'Salvar prazos'),
              ),
            ),
          ],
        ],
      ),
    );
  }
}
