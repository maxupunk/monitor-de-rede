import 'package:file_picker/file_picker.dart';
import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/models/admin_models.dart';
import 'package:netmonitor_app/features/core/presentation/backup/backup_restore_confirm.dart';
import 'package:netmonitor_app/features/core/providers/backup_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Componente reutilizável de restauração por arquivo (usado em `BackupPage` e no Onboarding).
class BackupFileRestoreCard extends ConsumerWidget {
  const BackupFileRestoreCard({super.key, required this.onRestored});

  final ValueChanged<BackupRestoreResponse> onRestored;

  Future<void> _pickFile(BuildContext context, WidgetRef ref) async {
    final notifier = ref.read(backupProvider.notifier);
    try {
      final file = await FilePicker.pickFile(
        type: FileType.custom,
        allowedExtensions: <String>['json', 'gz'],
      );
      if (file == null) return;
      final bytes = await file.readAsBytes();
      if (!context.mounted) return;
      await notifier.previewUploadedFile(bytes, file.name);
    } catch (err) {
      notifier.reportFileError(err);
    }
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final state = ref.watch(backupProvider);

    return SectionCard(
      title: 'Restaurar a partir de arquivo',
      subtitle:
          'Escolha um .json ou .json.gz exportado aqui. Mostramos o conteúdo antes de aplicar.',
      icon: Icons.upload_file_outlined,
      iconTone: SemanticTone.warning,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          if (state.fileError != null) ...<Widget>[
            NestedPanel(
              tone: SemanticTone.error,
              child: Text(state.fileError!),
            ),
            const SizedBox(height: 10),
          ],
          if (state.upload != null) ...<Widget>[
            // Enviado não é concluído: o servidor ainda confere e grava.
            LinearProgressIndicator(
              value: state.upload!.sent ? null : state.upload!.fraction,
            ),
            const SizedBox(height: 6),
            Text(switch ((state.upload!.sent, state.upload!.phase)) {
              (true, 'preview') => 'Conferindo o arquivo no servidor...',
              (true, _) =>
                'Restaurando no servidor. Pode levar alguns minutos.',
              _ =>
                'Enviando: ${formatBytes(state.upload!.sentBytes)} / ${formatBytes(state.upload!.totalBytes)}',
            }, style: context.textTheme.bodySmall),
            const SizedBox(height: 10),
          ],
          if (state.pendingCounts == null)
            FilledButton.tonalIcon(
              onPressed: state.upload != null
                  ? null
                  : () => _pickFile(context, ref),
              icon: const Icon(Icons.folder_open_outlined, size: 18),
              label: const Text('Escolher arquivo de backup'),
            )
          else ...<Widget>[
            NestedPanel(
              tone: state.pendingCounts!.isFull
                  ? SemanticTone.warning
                  : SemanticTone.info,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Text(
                    'Prévia de ${state.pendingName ?? 'arquivo'}',
                    style: const TextStyle(fontWeight: FontWeight.w700),
                  ),
                  if (state.pendingOrigin != null) ...<Widget>[
                    const SizedBox(height: 4),
                    Text(state.pendingOrigin!),
                  ],
                  const SizedBox(height: 6),
                  BackupCountsSummaryWidget(counts: state.pendingCounts!),
                  for (final warning in state.pendingWarnings)
                    Padding(
                      padding: const EdgeInsets.only(top: 8),
                      child: Text(
                        warning,
                        style: const TextStyle(fontWeight: FontWeight.w600),
                      ),
                    ),
                ],
              ),
            ),
            const SizedBox(height: 12),
            Wrap(
              spacing: 8,
              runSpacing: 8,
              children: <Widget>[
                FilledButton.icon(
                  onPressed: state.restoring
                      ? null
                      : () async {
                          final ok = await confirmBackupRestore(
                            context: context,
                            counts: state.pendingCounts!,
                            source: state.pendingName ?? 'arquivo',
                            safetyCopy:
                                state.plan?.storageDestinationId != null,
                            warnings: state.pendingWarnings,
                          );
                          if (!ok || !context.mounted) return;
                          final res = await ref
                              .read(backupProvider.notifier)
                              .restorePendingFile();
                          if (res != null) onRestored(res);
                        },
                  icon: const Icon(Icons.settings_backup_restore, size: 18),
                  label: Text(
                    state.restoring
                        ? 'Restaurando...'
                        : 'Restaurar este arquivo',
                  ),
                ),
                TextButton(
                  onPressed: state.restoring
                      ? null
                      : () => ref
                            .read(backupProvider.notifier)
                            .clearPendingFile(),
                  child: const Text('Cancelar arquivo'),
                ),
              ],
            ),
          ],
        ],
      ),
    );
  }
}

class BackupCountsSummaryWidget extends StatelessWidget {
  const BackupCountsSummaryWidget({super.key, required this.counts});

  final BackupCountsResponse counts;

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Wrap(
          spacing: 8,
          runSpacing: 6,
          children: <Widget>[
            SemanticChip(
              label: counts.isFull
                  ? 'Escopo: Completo'
                  : 'Escopo: Configuração',
              tone: counts.isFull ? SemanticTone.warning : SemanticTone.info,
              compact: true,
            ),
            SemanticChip(
              label: '${formatInteger(counts.totalRows)} registros',
              tone: SemanticTone.primary,
              compact: true,
            ),
          ],
        ),
        const SizedBox(height: 8),
        for (final t in counts.tables.take(10))
          Padding(
            padding: const EdgeInsets.symmetric(vertical: 2),
            child: Row(
              mainAxisAlignment: MainAxisAlignment.spaceBetween,
              children: <Widget>[
                Expanded(
                  child: Text(
                    t.label,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: context.textTheme.bodySmall,
                  ),
                ),
                const SizedBox(width: 8),
                Text(
                  formatInteger(t.rows),
                  style: const TextStyle(fontWeight: FontWeight.w700),
                ),
              ],
            ),
          ),
        if (counts.tables.length > 10)
          Text(
            '+ ${counts.tables.length - 10} tabela(s) adicional(is)',
            style: context.textTheme.bodySmall,
          ),
      ],
    );
  }
}
