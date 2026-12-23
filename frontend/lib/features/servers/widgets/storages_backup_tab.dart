import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/providers/backup_provider.dart';
import 'package:netmonitor_app/features/servers/models/storage_models.dart';
import 'package:netmonitor_app/features/servers/providers/databases_provider.dart';
import 'package:netmonitor_app/features/servers/providers/storages_provider.dart';
import 'package:netmonitor_app/features/servers/utils/server_utils.dart';
import 'package:netmonitor_app/features/servers/widgets/storage_explorer_sheet.dart';
import 'package:netmonitor_app/features/servers/widgets/storage_form_sheet.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

export 'storage_explorer_sheet.dart';
export 'storage_form_sheet.dart';

/// Aba "Destinos" (Storages) plugada no `BackupPage` via `BackupTabRegistry`.
class StoragesBackupTab extends ConsumerStatefulWidget {
  const StoragesBackupTab({super.key});

  @override
  ConsumerState<StoragesBackupTab> createState() => _StoragesBackupTabState();
}

class _StoragesBackupTabState extends ConsumerState<StoragesBackupTab> {
  final Set<int> _testingIds = <int>{};
  final Set<int> _openingIds = <int>{};

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(() async {
      await Future.wait<void>(<Future<void>>[
        ref.read(storagesProvider.notifier).fetchStorages(),
        ref.read(storagesProvider.notifier).fetchMeta(),
        ref.read(databasesProvider.notifier).fetchConnections(),
      ]);
    });
  }

  void _notify(String message) {
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(SnackBar(content: Text(message)));
  }

  Future<void> _openForm({int? editId}) async {
    StorageDestinationDetail? detail;
    if (editId != null) {
      if (!_openingIds.add(editId)) return;
      setState(() {});
      try {
        detail = await ref.read(storagesProvider.notifier).fetchDetail(editId);
      } catch (err) {
        if (mounted) {
          _notify('Não foi possível abrir o destino: ${describeError(err)}');
        }
        return;
      } finally {
        if (mounted) setState(() => _openingIds.remove(editId));
      }
    }
    if (!mounted) return;
    await showStorageFormSheet(context, existing: detail);
  }

  Future<void> _testSaved(StorageDestinationResponse storage) async {
    if (!_testingIds.add(storage.id)) return;
    setState(() {});
    try {
      final result = await ref
          .read(storagesProvider.notifier)
          .testSaved(storage.id);
      if (!mounted) return;
      _notify(
        result.ok
            ? '${storage.name}: ${result.message}'
            : '${storage.name} falhou no teste: ${result.message}',
      );
    } catch (err) {
      if (!mounted) return;
      _notify('${storage.name} não respondeu: ${describeError(err)}');
    } finally {
      if (mounted) setState(() => _testingIds.remove(storage.id));
    }
  }

  Future<void> _openExplorer(StorageDestinationResponse storage) =>
      showStorageExplorerSheet(context, storage: storage);

  Future<void> _remove(
    StorageDestinationResponse storage,
    int linkedDbCount,
  ) async {
    final plan = ref.read(backupProvider).plan;
    final systemNote = plan == null
        ? 'Se o backup do NetMonitor usa este destino, ele também para.'
        : plan.storageDestinationId == storage.id
        ? 'O backup automático do NetMonitor usa este destino e também para.'
        : 'O backup do NetMonitor não usa este destino.';
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Excluir destino ${storage.name}?',
      message:
          '${linkedDbCount > 0 ? '${countNoun(linkedDbCount, 'banco fica', 'bancos ficam')} sem destino e sem backup automático até você escolher outro. ' : ''}'
          '$systemNote\n\n'
          'Os arquivos guardados não são apagados, mas as cópias dele deixam de '
          'poder ser baixadas ou restauradas pelo histórico: será preciso '
          'buscar o arquivo no destino e usar "Importar cópia".',
      confirmLabel: 'Excluir destino',
      tone: SemanticTone.error,
    );
    if (!confirmed || !mounted) return;
    try {
      await ref.read(storagesProvider.notifier).remove(storage.id);
      if (!mounted) return;
      ref.read(databasesProvider.notifier).fetchConnections();
      ref.read(backupProvider.notifier).refreshPlanIfLoaded();
      _notify('Destino ${storage.name} excluído.');
    } catch (err) {
      if (mounted) {
        _notify(
          '${storage.name} não foi excluído: ${describeActionError(err)}',
        );
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(storagesProvider);
    final dbConnections = ref.watch(databasesProvider).connections;
    final systemStorageId = ref.watch(
      backupProvider.select((s) => s.plan?.storageDestinationId),
    );
    final isCompact = MediaQuery.sizeOf(context).width < 680;

    return RefreshIndicator(
      onRefresh: () => ref.read(storagesProvider.notifier).fetchStorages(),
      child: ListView(
        padding: const EdgeInsets.only(top: 12, bottom: 24),
        children: <Widget>[
          if (isCompact)
            Row(
              children: <Widget>[
                Expanded(
                  child: Text(
                    'Destinos de armazenamento',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: context.textTheme.titleLarge?.copyWith(
                      fontWeight: FontWeight.w800,
                    ),
                  ),
                ),
                FilledButton.icon(
                  onPressed: () => _openForm(),
                  icon: const Icon(Icons.add, size: 18),
                  label: const Text('Novo'),
                ),
                IconButton(
                  tooltip: 'Atualizar',
                  onPressed: state.loading
                      ? null
                      : () =>
                            ref.read(storagesProvider.notifier).fetchStorages(),
                  icon: const Icon(Icons.refresh, size: 20),
                ),
              ],
            )
          else
            SearchFilterHeader(
              title: 'Destinos de armazenamento',
              subtitle:
                  'Onde as cópias de backup do NetMonitor e dos bancos ficam salvas.',
              actions: <Widget>[
                OutlinedButton.icon(
                  onPressed: state.loading
                      ? null
                      : () =>
                            ref.read(storagesProvider.notifier).fetchStorages(),
                  icon: const Icon(Icons.refresh, size: 18),
                  label: const Text('Atualizar'),
                ),
                FilledButton.icon(
                  onPressed: () => _openForm(),
                  icon: const Icon(Icons.add),
                  label: const Text('Novo destino'),
                ),
              ],
            ),
          const SizedBox(height: 12),

          if (state.error != null) ...<Widget>[
            InlineErrorPanel(
              message: state.error!,
              onRetry: () =>
                  ref.read(storagesProvider.notifier).fetchStorages(),
            ),
            const SizedBox(height: 12),
          ],

          if (state.loading && !state.loaded)
            const LoadingStateView(message: 'Carregando destinos...')
          else if (state.storages.isEmpty && state.error != null)
            // Não carregou: dizer "nenhum destino" seria falso.
            const SizedBox.shrink()
          else if (state.storages.isEmpty)
            EmptyStateView(
              title: 'Nenhum destino configurado',
              description:
                  'Adicione uma pasta local, servidor SFTP, Amazon S3, Cloudflare R2, MinIO, GCS ou Azure Blob.',
              icon: Icons.cloud_upload_outlined,
              action: FilledButton.icon(
                onPressed: () => _openForm(),
                icon: const Icon(Icons.add),
                label: const Text('Criar primeiro destino'),
              ),
            )
          else
            ResponsiveGrid(
              xs: 1,
              sm: 1,
              md: 2,
              lg: 2,
              xl: 2,
              children: state.storages
                  .map((storage) {
                    final info = storageProviderInfo(storage.provider);
                    final usedByDbs = dbConnections
                        .where((c) => c.storageDestinationId == storage.id)
                        .toList(growable: false);
                    final usedBySystem = systemStorageId == storage.id;
                    final users = <String>[
                      if (usedBySystem) 'NetMonitor',
                      ...usedByDbs.map((c) => c.name),
                    ];
                    return SectionCard(
                      title: storage.name,
                      subtitle: info.label,
                      icon: info.icon,
                      iconTone: storage.hasUnreadableCredentials
                          ? SemanticTone.error
                          : info.tone,
                      trailing: SemanticChip(
                        label: users.isEmpty ? 'Sem uso' : 'Em uso',
                        tone: users.isNotEmpty
                            ? SemanticTone.info
                            : SemanticTone.secondary,
                        compact: true,
                      ),
                      footer: SymmetricalActionBar(
                        spacing: 8,
                        runSpacing: 8,
                        children: <Widget>[
                          FilledButton.tonalIcon(
                            onPressed: () => _openExplorer(storage),
                            icon: const Icon(Icons.folder_open, size: 16),
                            label: const Text('Explorar'),
                          ),
                          OutlinedButton.icon(
                            onPressed: _testingIds.contains(storage.id)
                                ? null
                                : () => _testSaved(storage),
                            icon: _testingIds.contains(storage.id)
                                ? const SizedBox(
                                    width: 16,
                                    height: 16,
                                    child: CircularProgressIndicator(
                                      strokeWidth: 2,
                                    ),
                                  )
                                : const Icon(Icons.network_check, size: 16),
                            label: Text(
                              _testingIds.contains(storage.id)
                                  ? 'Testando...'
                                  : 'Testar',
                            ),
                          ),
                          OutlinedButton.icon(
                            onPressed: _openingIds.contains(storage.id)
                                ? null
                                : () => _openForm(editId: storage.id),
                            icon: const Icon(Icons.edit_outlined, size: 16),
                            label: const Text('Editar'),
                          ),
                          OutlinedButton.icon(
                            onPressed: () => _remove(storage, usedByDbs.length),
                            icon: Icon(
                              Icons.delete_outline,
                              size: 16,
                              color: context.colorScheme.error,
                            ),
                            label: Text(
                              'Excluir',
                              style: TextStyle(
                                color: context.colorScheme.error,
                              ),
                            ),
                          ),
                        ],
                      ),
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: <Widget>[
                          if (storage.hasUnreadableCredentials)
                            const NestedPanel(
                              tone: SemanticTone.error,
                              child: Text(
                                'Credencial ilegível — edite e informe de novo.',
                              ),
                            )
                          else
                            KeyValueRow(
                              label: 'Localização',
                              value: storage.target ?? '—',
                              monospace: true,
                            ),
                          if (users.isNotEmpty)
                            KeyValueRow(
                              label: 'Usado por',
                              value: users.join(', '),
                            ),
                        ],
                      ),
                    );
                  })
                  .toList(growable: false),
            ),
        ],
      ),
    );
  }
}
