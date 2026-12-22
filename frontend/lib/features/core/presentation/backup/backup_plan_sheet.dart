import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/features/core/models/admin_models.dart';
import 'package:netmonitor_app/features/core/providers/backup_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Formulário do plano de backup automático do NetMonitor.
///
/// Os destinos vêm do provider, não de uma cópia do momento da abertura: a
/// lista pode chegar depois, e a falha em carregá-la não pode apagar o destino
/// que o plano já usa.
class BackupPlanSheetBody extends ConsumerStatefulWidget {
  const BackupPlanSheetBody({super.key, required this.plan});

  final SystemBackupPlan plan;

  @override
  ConsumerState<BackupPlanSheetBody> createState() =>
      _BackupPlanSheetBodyState();
}

class _BackupPlanSheetBodyState extends ConsumerState<BackupPlanSheetBody> {
  int? _pickedStorageId;
  bool _storageTouched = false;
  bool? _pickedEnabled;
  late final TextEditingController _intervalCtrl = TextEditingController(
    text: '${widget.plan.backupIntervalHours}',
  );
  late final TextEditingController _retentionCtrl = TextEditingController(
    text: '${widget.plan.backupRetention}',
  );
  bool _saving = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    // Um destino criado agora há pouco na outra aba precisa aparecer aqui.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) ref.read(backupProvider.notifier).fetchPlan();
    });
  }

  @override
  void dispose() {
    _intervalCtrl.dispose();
    _retentionCtrl.dispose();
    super.dispose();
  }

  int? _storageId(List<StorageOptionRef> storages) => _storageTouched
      ? _pickedStorageId
      : widget.plan.storageDestinationId ?? storages.firstOrNull?.id;

  /// Sem destino salvo o plano nunca funcionou: sugere ligado.
  bool get _enabled =>
      _pickedEnabled ??
      (widget.plan.storageDestinationId == null || widget.plan.backupEnabled);

  static String? _rangeError(String text, int max, String unit) {
    final value = int.tryParse(text.trim());
    return value == null || value < 1 || value > max
        ? 'De 1 a $max $unit'
        : null;
  }

  String? get _intervalError => _rangeError(_intervalCtrl.text, 720, 'horas');
  String? get _retentionError =>
      _rangeError(_retentionCtrl.text, 365, 'cópias');

  Future<void> _save(int? storageId) async {
    final messenger = ScaffoldMessenger.of(context);
    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      final saved = await ref
          .read(backupProvider.notifier)
          .savePlan(
            storageDestinationId: storageId,
            backupEnabled: storageId != null && _enabled,
            backupIntervalHours: int.parse(_intervalCtrl.text.trim()),
            backupRetention: int.parse(_retentionCtrl.text.trim()),
          );
      if (mounted) Navigator.of(context).pop();
      messenger.showSnackBar(
        SnackBar(
          content: Text(
            saved.backupEnabled
                ? 'Plano salvo. Backup automático ligado.'
                : 'Plano salvo. Backup automático desligado.',
          ),
        ),
      );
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
    final state = ref.watch(backupProvider);
    final storages = state.storages;
    final storageId = _storageId(storages);
    final listed = storages.any((s) => s.id == storageId);
    final valid = _intervalError == null && _retentionError == null;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (state.storagesError != null) ...<Widget>[
          NestedPanel(
            tone: SemanticTone.error,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                Text(
                  'Não foi possível listar os destinos: ${state.storagesError}',
                ),
                const SizedBox(height: 8),
                Align(
                  alignment: Alignment.centerRight,
                  child: OutlinedButton.icon(
                    onPressed: state.loading
                        ? null
                        : () => ref.read(backupProvider.notifier).fetchPlan(),
                    icon: const Icon(Icons.refresh, size: 16),
                    label: const Text('Tentar novamente'),
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(height: 12),
        ],
        AppDropdownFormField<int?>(
          key: ValueKey<(int?, bool)>((storageId, listed)),
          initialValue: storageId,
          decoration: InputDecoration(
            labelText: 'Destino de armazenamento',
            helperText:
                storages.isEmpty &&
                    state.storagesError == null &&
                    !state.loading
                ? 'Nenhum destino cadastrado — crie um na aba Destinos.'
                : null,
            helperMaxLines: 2,
          ),
          items: <DropdownMenuItem<int?>>[
            const DropdownMenuItem<int?>(
              value: null,
              child: Text('Nenhum destino', overflow: TextOverflow.ellipsis),
            ),
            if (storageId != null && !listed)
              DropdownMenuItem<int?>(
                value: storageId,
                child: Text(
                  widget.plan.storageDestinationName ?? 'Destino atual',
                  overflow: TextOverflow.ellipsis,
                ),
              ),
            for (final s in storages)
              DropdownMenuItem<int?>(
                value: s.id,
                child: Text(
                  '${s.name} (${s.kind})',
                  overflow: TextOverflow.ellipsis,
                ),
              ),
          ],
          onChanged: (v) => setState(() {
            _storageTouched = true;
            _pickedStorageId = v;
          }),
        ),
        const SizedBox(height: 12),
        ResponsiveFieldRow(
          breakpoint: 480,
          children: <Widget>[
            TextField(
              controller: _intervalCtrl,
              keyboardType: TextInputType.number,
              inputFormatters: <TextInputFormatter>[
                FilteringTextInputFormatter.digitsOnly,
              ],
              onChanged: (_) => setState(() {}),
              decoration: InputDecoration(
                labelText: 'Fazer a cada (horas)',
                helperText: '24 = uma vez por dia',
                errorText: _intervalError,
              ),
            ),
            TextField(
              controller: _retentionCtrl,
              keyboardType: TextInputType.number,
              inputFormatters: <TextInputFormatter>[
                FilteringTextInputFormatter.digitsOnly,
              ],
              onChanged: (_) => setState(() {}),
              decoration: InputDecoration(
                labelText: 'Cópias guardadas',
                helperText: 'As mais antigas são apagadas do destino',
                helperMaxLines: 2,
                errorText: _retentionError,
              ),
            ),
          ],
        ),
        const SizedBox(height: 8),
        SwitchListTile(
          contentPadding: EdgeInsets.zero,
          value: storageId != null && _enabled,
          onChanged: storageId == null
              ? null
              : (v) => setState(() => _pickedEnabled = v),
          title: const Text('Backup automático habilitado'),
          subtitle: storageId == null
              ? Text(
                  storages.isEmpty
                      ? 'Cadastre um destino na aba Destinos para ativar o agendamento.'
                      : 'Selecione um destino de armazenamento acima para ativar o agendamento.',
                )
              : null,
        ),
        if (_error != null) ...<Widget>[
          const SizedBox(height: 8),
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
        ],
        const SizedBox(height: 14),
        FilledButton.icon(
          onPressed: _saving || !valid ? null : () => _save(storageId),
          icon: _saving
              ? const SizedBox(
                  width: 16,
                  height: 16,
                  child: CircularProgressIndicator(strokeWidth: 2),
                )
              : const Icon(Icons.save_outlined),
          label: Text(_saving ? 'Salvando...' : 'Salvar plano'),
        ),
      ],
    );
  }
}
