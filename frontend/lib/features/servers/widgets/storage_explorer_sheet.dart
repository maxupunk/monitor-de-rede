import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/file_download.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/storage_models.dart';
import 'package:netmonitor_app/features/servers/providers/storages_provider.dart';
import 'package:netmonitor_app/features/servers/utils/latest_request.dart';
import 'package:netmonitor_app/features/servers/utils/server_utils.dart';
import 'package:netmonitor_app/features/servers/widgets/inline_error_panel.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Abre o explorador modal de arquivos/pastas de um destino de armazenamento.
Future<void> showStorageExplorerSheet(
  BuildContext context, {
  required StorageDestinationResponse storage,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Explorar · ${storage.name}',
    subtitle: storage.target ?? storageProviderInfo(storage.provider).label,
    maxWidth: 740,
    builder: (_) => StorageExplorerBody(storage: storage),
  );
}

class StorageExplorerBody extends ConsumerStatefulWidget {
  const StorageExplorerBody({super.key, required this.storage});
  final StorageDestinationResponse storage;

  @override
  ConsumerState<StorageExplorerBody> createState() =>
      _StorageExplorerBodyState();
}

class _StorageExplorerBodyState extends ConsumerState<StorageExplorerBody> {
  String _path = '';
  List<StorageObject> _objects = const <StorageObject>[];
  String? _nextCursor;
  bool _loading = true;
  String? _error;

  /// Repete o que falhou, e não a pasta em que a tela já estava.
  VoidCallback? _retry;
  final LatestRequest _browseRequest = LatestRequest();

  /// Itens com download ou exclusão em curso.
  final Set<String> _busyKeys = <String>{};

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(() => _browse(''));
  }

  Future<void> _browse(
    String path, {
    String? cursor,
    bool append = false,
  }) async {
    final ticket = _browseRequest.begin();
    setState(() {
      _loading = true;
      _error = null;
    });
    try {
      final resp = await ref
          .read(storagesProvider.notifier)
          .browse(widget.storage.id, path, cursor: cursor);
      if (!mounted || !_browseRequest.isCurrent(ticket)) return;
      setState(() {
        _path = resp.path;
        _objects = append
            ? <StorageObject>[..._objects, ...resp.objects]
            : resp.objects;
        _nextCursor = resp.nextCursor;
        _loading = false;
      });
    } catch (err) {
      if (!mounted || !_browseRequest.isCurrent(ticket)) return;
      setState(() {
        _retry = () => _browse(path, cursor: cursor, append: append);
        _error = describeError(err, fallback: 'Erro ao explorar destino.');
        _loading = false;
      });
    }
  }

  Future<void> _download(StorageObject obj) async {
    setState(() {
      _busyKeys.add(obj.key);
      _error = null;
    });
    try {
      final res = await ref
          .read(storagesProvider.notifier)
          .downloadObject(widget.storage.id, obj.key);
      if (!mounted) return;
      await saveOrShareBytes(
        context: context,
        bytes: res.bytes,
        filename: obj.name,
      );
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _retry = () => _download(obj);
        _error = 'Não foi possível baixar ${obj.name}: ${describeError(err)}';
      });
    } finally {
      if (mounted) setState(() => _busyKeys.remove(obj.key));
    }
  }

  Future<void> _delete(StorageObject obj) async {
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Apagar ${obj.isDirectory ? 'pasta' : 'arquivo'} ${obj.name}?',
      message: obj.isDirectory
          ? 'Todos os arquivos desta pasta, inclusive cópias de backup, são '
                'apagados do destino e não podem ser recuperados.'
          : 'O arquivo é apagado do destino e não pode ser recuperado. Se for '
                'uma cópia de backup, ela não poderá mais ser restaurada.',
      confirmLabel: 'Apagar',
      tone: SemanticTone.error,
    );
    if (!confirmed || !mounted) return;
    setState(() {
      _busyKeys.add(obj.key);
      _error = null;
    });
    try {
      await ref
          .read(storagesProvider.notifier)
          .deleteObject(widget.storage.id, obj.key, directory: obj.isDirectory);
      if (mounted) await _browse(_path);
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _retry = () => _browse(_path);
        _error = '${obj.name} não foi apagado: ${describeActionError(err)}';
      });
    } finally {
      if (mounted) setState(() => _busyKeys.remove(obj.key));
    }
  }

  @override
  Widget build(BuildContext context) {
    final segments = _path
        .split('/')
        .where((s) => s.isNotEmpty)
        .toList(growable: false);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Wrap(
          spacing: 4,
          runSpacing: 4,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: <Widget>[
            ActionChip(label: const Text('Raiz'), onPressed: () => _browse('')),
            for (var i = 0; i < segments.length; i++) ...<Widget>[
              const Icon(Icons.chevron_right, size: 16),
              ActionChip(
                label: Text(segments[i]),
                onPressed: () => _browse(segments.take(i + 1).join('/')),
              ),
            ],
          ],
        ),
        const SizedBox(height: 12),
        if (_error != null) ...<Widget>[
          InlineErrorPanel(message: _error!, onRetry: () => _retry?.call()),
          const SizedBox(height: 10),
        ],
        if (_loading && _objects.isNotEmpty) ...<Widget>[
          const LinearProgressIndicator(),
          const SizedBox(height: 10),
        ],
        if (_loading && _objects.isEmpty)
          const LoadingStateView(message: 'Listando arquivos...')
        else if (_objects.isEmpty && _error != null)
          const SizedBox.shrink()
        else if (_objects.isEmpty)
          const EmptyStateView(title: 'Pasta vazia', icon: Icons.folder_open)
        else ...<Widget>[
          ..._objects.map(
            (obj) => ListTile(
              contentPadding: EdgeInsets.zero,
              leading: Icon(
                obj.isDirectory
                    ? Icons.folder_outlined
                    : Icons.insert_drive_file_outlined,
              ),
              title: Text(
                obj.name,
                style: const TextStyle(fontWeight: FontWeight.w600),
              ),
              subtitle: Text(
                obj.isDirectory
                    ? 'Pasta'
                    : <String>[
                        if (obj.size != null) formatBytes(obj.size),
                        if (obj.lastModified != null)
                          formatDateTime(obj.lastModified),
                      ].join(' · '),
              ),
              onTap: obj.isDirectory ? () => _browse(obj.key) : null,
              trailing: _busyKeys.contains(obj.key)
                  ? const SizedBox(
                      width: 20,
                      height: 20,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : Wrap(
                      spacing: 4,
                      children: <Widget>[
                        if (!obj.isDirectory)
                          IconButton(
                            tooltip: 'Baixar',
                            icon: const Icon(Icons.download_outlined),
                            onPressed: () => _download(obj),
                          ),
                        IconButton(
                          tooltip: 'Apagar',
                          icon: const Icon(Icons.delete_outline),
                          onPressed: () => _delete(obj),
                        ),
                      ],
                    ),
            ),
          ),
          if (_nextCursor != null)
            Padding(
              padding: const EdgeInsets.only(top: 10),
              child: OutlinedButton(
                onPressed: _loading
                    ? null
                    : () => _browse(_path, cursor: _nextCursor, append: true),
                child: const Text('Carregar mais'),
              ),
            ),
        ],
      ],
    );
  }
}
