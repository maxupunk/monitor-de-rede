import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/models/admin_models.dart';
import 'package:netmonitor_app/features/core/presentation/backup/backup_restore_confirm.dart';
import 'package:netmonitor_app/features/core/providers/backup_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Cópias do NetMonitor guardadas no destino do plano, com restauração.
class BackupCopiesSheetBody extends ConsumerStatefulWidget {
  const BackupCopiesSheetBody({super.key, required this.storageId});

  final int storageId;

  @override
  ConsumerState<BackupCopiesSheetBody> createState() =>
      _BackupCopiesSheetBodyState();
}

class _BackupCopiesSheetBodyState extends ConsumerState<BackupCopiesSheetBody> {
  late Future<List<SystemBackupCopy>> _copies = _load();
  String? _actingKey;
  bool _restoring = false;
  String? _error;

  Future<List<SystemBackupCopy>> _load() =>
      ref.read(backupProvider.notifier).listCopies(storageId: widget.storageId);

  Future<void> _restore(SystemBackupCopy copy) async {
    // Capturados antes: a folha pode ser fechada no meio, e o resultado
    // precisa aparecer mesmo assim.
    final messenger = ScaffoldMessenger.of(context);
    final notifier = ref.read(backupProvider.notifier);
    setState(() {
      _actingKey = copy.key;
      _error = null;
    });
    try {
      final preview = await notifier.previewCopy(widget.storageId, copy.key);
      if (!mounted) return;
      final confirmed = await confirmBackupRestore(
        context: context,
        counts: preview.counts,
        source: copy.name,
        // O próprio destino recebe a cópia de antes.
        safetyCopy: true,
        warnings: preview.warnings,
      );
      if (!mounted) return;
      if (!confirmed) {
        setState(() => _actingKey = null);
        return;
      }
      setState(() => _restoring = true);
      final restored = await notifier.restoreCopy(widget.storageId, copy.key);
      if (mounted) Navigator.of(context).pop();
      messenger.showSnackBar(
        SnackBar(
          content: Text(
            'Cópia restaurada: ${formatInteger(restored.totalRows)} registros.',
          ),
        ),
      );
    } catch (err) {
      final message = describeActionError(err);
      if (mounted) {
        setState(() {
          _actingKey = null;
          _restoring = false;
          _error = message;
        });
      } else {
        messenger.showSnackBar(SnackBar(content: Text(message)));
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    return FutureBuilder<List<SystemBackupCopy>>(
      future: _copies,
      builder: (context, snapshot) {
        if (snapshot.connectionState != ConnectionState.done) {
          return const LoadingStateView(
            message: 'Listando cópias disponíveis...',
          );
        }
        if (snapshot.hasError) {
          return ErrorStateView(
            title: 'Não foi possível listar as cópias',
            message: describeError(snapshot.error),
            onRetry: () => setState(() {
              _copies = _load();
            }),
          );
        }
        final copies = snapshot.data ?? const <SystemBackupCopy>[];
        if (copies.isEmpty) {
          return const EmptyStateView(
            title: 'Nenhuma cópia neste destino',
            description:
                'Feche e use "Fazer backup agora" para criar a primeira.',
            icon: Icons.cloud_off_outlined,
          );
        }
        return Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            const Text(
              'As cópias do destino guardam só as configurações, sem '
              'histórico nem usuários. Antes de aplicar, mostramos o que muda.',
            ),
            const SizedBox(height: 10),
            if (_error != null) ...<Widget>[
              NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
              const SizedBox(height: 10),
            ],
            if (_restoring) ...<Widget>[
              const LinearProgressIndicator(),
              const SizedBox(height: 6),
              const Text('Restaurando. Pode levar alguns minutos.'),
              const SizedBox(height: 10),
            ],
            for (final copy in copies) ...<Widget>[
              _CopyTile(
                copy: copy,
                acting: _actingKey == copy.key,
                onRestore: _actingKey == null ? () => _restore(copy) : null,
              ),
              const Divider(height: 1),
            ],
          ],
        );
      },
    );
  }
}

class _CopyTile extends StatelessWidget {
  const _CopyTile({
    required this.copy,
    required this.acting,
    required this.onRestore,
  });

  final SystemBackupCopy copy;
  final bool acting;
  final VoidCallback? onRestore;

  @override
  Widget build(BuildContext context) {
    return ListTile(
      contentPadding: EdgeInsets.zero,
      leading: const Icon(Icons.inventory_2_outlined),
      title: Text(
        copy.lastModified != null
            ? formatDateTime(copy.lastModified)
            : copy.name,
        style: const TextStyle(fontWeight: FontWeight.w700),
      ),
      subtitle: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Text(
            // O destino pode não informar o tamanho; nenhuma cópia tem 0 byte.
            copy.size > 0
                ? '${copy.name} · ${formatBytes(copy.size)}'
                : copy.name,
            maxLines: 2,
            overflow: TextOverflow.ellipsis,
          ),
          if (copy.sameInstallation == false)
            const Padding(
              padding: EdgeInsets.only(top: 4),
              child: SemanticChip(
                label: 'De outro NetMonitor',
                tone: SemanticTone.warning,
                compact: true,
              ),
            ),
        ],
      ),
      trailing: FilledButton.tonalIcon(
        onPressed: onRestore,
        icon: acting
            ? const SizedBox(
                width: 16,
                height: 16,
                child: CircularProgressIndicator(strokeWidth: 2),
              )
            : const Icon(Icons.restore, size: 17),
        label: const Text('Restaurar'),
      ),
    );
  }
}
