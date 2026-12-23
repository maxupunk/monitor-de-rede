import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/file_download.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/docker_models.dart';
import 'package:netmonitor_app/features/servers/providers/docker_provider.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_action_feedback.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_empty_list.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Aba "Volumes" do Docker (`/docker/volumes`).
class DockerVolumesPage extends ConsumerStatefulWidget {
  const DockerVolumesPage({super.key});

  @override
  ConsumerState<DockerVolumesPage> createState() => _DockerVolumesPageState();
}

class _DockerVolumesPageState extends ConsumerState<DockerVolumesPage> {
  final TextEditingController _searchController = TextEditingController();
  String _search = '';

  /// Volumes com a exportação em curso: baixar um grande leva minutos.
  final Set<String> _exporting = <String>{};

  @override
  void dispose() {
    _searchController.dispose();
    super.dispose();
  }

  Future<void> _exportVolume(String name) async {
    if (!_exporting.add(name)) return;
    setState(() {});
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(
          'Exportando $name… O arquivo é salvo quando a cópia terminar.',
        ),
      ),
    );
    try {
      final result = await ref.read(dockerProvider.notifier).exportVolume(name);
      if (!mounted) return;
      final safe = sanitizeFileSlug(name, fallback: 'volume');
      final stamp = formatFileTimestamp();
      await saveOrShareBytes(
        context: context,
        bytes: result.bytes,
        filename: result.filename ?? 'volume-$safe-$stamp.tar.gz',
        mimeType: 'application/gzip',
      );
    } catch (err) {
      if (!mounted) return;
      await showDockerActionError(
        context,
        'Erro ao exportar o volume $name: ${describeError(err)}',
      );
    } finally {
      _exporting.remove(name);
      if (mounted) setState(() {});
    }
  }

  Future<void> _removeVolume(DockerVolumeSummary volume) async {
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Remover volume ${volume.name}?',
      message:
          'Todos os arquivos gravados neste volume serão apagados permanentemente.',
      confirmLabel: 'Remover volume',
      tone: SemanticTone.error,
    );
    if (!confirmed || !mounted) return;
    await runDockerAction(
      context,
      (docker) => docker.removeVolume(volume.name),
      success: 'Volume ${volume.name} removido.',
    );
  }

  Future<void> _inspectVolume(
    DockerVolumeSummary volume,
    bool canExport,
  ) async {
    await showAdaptiveFormSheet<void>(
      context: context,
      title: volume.name,
      subtitle: 'Driver ${volume.driver} · Escopo ${volume.scope}',
      builder: (_) => _VolumeDetailBody(
        volumeName: volume.name,
        canExport: canExport,
        exporting: _exporting.contains(volume.name),
        onExport: () => _exportVolume(volume.name),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final docker = ref.watch(dockerProvider);
    final isAdmin = ref.watch(authProvider).isAdmin;
    final canExport = isAdmin && docker.can('volume_export');
    final canLifecycle = isAdmin && docker.can('lifecycle');

    final term = _search.trim().toLowerCase();
    final filtered = docker.current.volumes
        .where((v) {
          if (term.isEmpty) return true;
          return '${v.name} ${v.driver} ${v.composeProject ?? ''}'
              .toLowerCase()
              .contains(term);
        })
        .toList(growable: false);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        UnifiedFilterBar(
          searchController: _searchController,
          searchHint: 'Buscar volume por nome, driver ou projeto...',
          onSearchChanged: (v) => setState(() => _search = v),
        ),
        const SizedBox(height: 14),
        if (filtered.isEmpty)
          DockerEmptyList(
            loaded: docker.current.inventoryLoaded,
            title: 'Nenhum volume encontrado',
            icon: Icons.storage_outlined,
          )
        else
          ...filtered.map(
            (vol) => Padding(
              padding: const EdgeInsets.only(bottom: 10),
              child: Card(
                elevation: 2,
                shape: RoundedRectangleBorder(
                  borderRadius: AppTheme.borderRadius,
                ),
                child: ListTile(
                  onTap: () => _inspectVolume(vol, canExport),
                  leading: const Icon(Icons.storage_outlined),
                  title: Text(
                    vol.name,
                    style: const TextStyle(fontWeight: FontWeight.w700),
                  ),
                  subtitle: Text(
                    'Driver: ${vol.driver} · Escopo: ${vol.scope}'
                    '${vol.composeProject != null ? ' · Projeto: ${vol.composeProject}' : ''}'
                    '${vol.createdAt != null ? ' · ${formatDateTime(vol.createdAt)}' : ''}',
                  ),
                  trailing: Wrap(
                    spacing: 4,
                    children: <Widget>[
                      if (canExport)
                        IconButton(
                          tooltip: _exporting.contains(vol.name)
                              ? 'Exportando…'
                              : 'Exportar .tar.gz',
                          icon: _exporting.contains(vol.name)
                              ? const SizedBox.square(
                                  dimension: 18,
                                  child: CircularProgressIndicator(
                                    strokeWidth: 2,
                                  ),
                                )
                              : const Icon(Icons.download_outlined),
                          onPressed: _exporting.contains(vol.name)
                              ? null
                              : () => _exportVolume(vol.name),
                        ),
                      if (canLifecycle)
                        IconButton(
                          tooltip: 'Remover volume',
                          icon: const Icon(Icons.delete_outline),
                          onPressed: () => _removeVolume(vol),
                        ),
                    ],
                  ),
                ),
              ),
            ),
          ),
      ],
    );
  }
}

class _VolumeDetailBody extends ConsumerStatefulWidget {
  const _VolumeDetailBody({
    required this.volumeName,
    required this.canExport,
    required this.exporting,
    required this.onExport,
  });

  final String volumeName;
  final bool canExport;

  /// Já havia uma exportação dele em curso ao abrir.
  final bool exporting;
  final Future<void> Function() onExport;

  @override
  ConsumerState<_VolumeDetailBody> createState() => _VolumeDetailBodyState();
}

class _VolumeDetailBodyState extends ConsumerState<_VolumeDetailBody> {
  DockerVolumeDetail? _detail;
  bool _loading = true;
  String? _error;
  late bool _exporting = widget.exporting;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(_load);
  }

  Future<void> _export() async {
    setState(() => _exporting = true);
    await widget.onExport();
    if (mounted) setState(() => _exporting = false);
  }

  Future<void> _load() async {
    setState(() {
      _loading = true;
      _error = null;
    });
    try {
      final d = await ref
          .read(dockerProvider.notifier)
          .fetchVolumeDetail(widget.volumeName);
      if (!mounted) return;
      setState(() {
        _detail = d;
        _loading = false;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _error = describeError(err, fallback: 'Erro ao inspecionar volume.');
        _loading = false;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    if (_loading) {
      return const LoadingStateView(message: 'Inspecionando volume...');
    }
    if (_error != null) return ErrorStateView(message: _error!, onRetry: _load);
    final d = _detail!;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        KeyValueRow(label: 'Driver', value: d.driver),
        KeyValueRow(label: 'Escopo', value: d.scope),
        KeyValueRow(label: 'Criado em', value: formatDateTime(d.createdAt)),
        KeyValueRow(
          label: 'Mountpoint',
          value: d.mountpoint,
          monospace: true,
          copyable: true,
        ),
        if (d.options.isNotEmpty) ...<Widget>[
          const SizedBox(height: 10),
          CodeViewer(
            title: 'Opções do volume',
            code: d.options.entries
                .map((e) => '${e.key}=${e.value}')
                .join('\n'),
          ),
        ],
        if (widget.canExport) ...<Widget>[
          const SizedBox(height: 14),
          FilledButton.icon(
            onPressed: _exporting ? null : _export,
            icon: const Icon(Icons.download_outlined),
            label: Text(
              _exporting ? 'Exportando…' : 'Exportar volume (.tar.gz)',
            ),
          ),
        ],
      ],
    );
  }
}
