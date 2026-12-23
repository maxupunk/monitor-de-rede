import 'dart:convert';

import 'package:file_picker/file_picker.dart';
import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/file_download.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/plugin_presentation.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/providers/plugins_provider.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_devices_sheet.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_editor_dialog.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_kind_widgets.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_library_card.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_review_dialog.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

int _sortRank(PluginSummary p) {
  if (p.status == 'quarantine') return 0;
  if (p.status == 'tested') return 1;
  if (p.status == 'draft') return 2;
  if (p.status == 'active' && p.installedCount > 0) return 3;
  if (p.status == 'active') return 4;
  if (p.isNeverActivatedBuiltin) return 5;
  return 6; // manualmente desativado
}

/// Página `/plugins` (`area: ProductArea.network`, `requiresAdmin: true`).
///
/// Organiza os plugins em dois grupos claros:
/// 1. **Gerais (Multi-dispositivo)**: aplicativos que gerenciam vários
///    dispositivos em um único painel centralizado.
/// 2. **Por dispositivo (Individual)**: plugins que rodam diretamente dentro
///    da aba Plugins de cada dispositivo compatível.
///
/// Qualquer plugin pode ser instalado em dispositivos diretamente por aqui ou
/// pela aba Plugins de cada dispositivo (`/devices/:id`).
class PluginsPage extends ConsumerStatefulWidget {
  const PluginsPage({super.key});

  @override
  ConsumerState<PluginsPage> createState() => _PluginsPageState();
}

class _PluginsPageState extends ConsumerState<PluginsPage> {
  final _searchCtrl = TextEditingController();

  /// `'all'` | `'general'` | `'device'`
  String _kindFilter = 'all';

  /// `'all'` | `'active'` | `'available'` | `'pending'` | `'disabled'`
  String _statusFilter = 'all';
  String _query = '';

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      ref.read(pluginsProvider.notifier).fetchLibrary();
    });
  }

  @override
  void dispose() {
    _searchCtrl.dispose();
    super.dispose();
  }

  Future<void> _importPluginFile() async {
    final file = await FilePicker.pickFile(
      type: FileType.custom,
      allowedExtensions: const <String>['json'],
    );
    if (file == null) return;
    try {
      final bytes = await file.readAsBytes();
      if (!mounted) return;
      final raw = jsonDecode(utf8.decode(bytes)) as Map<String, dynamic>;
      final pkg = PluginPackage.fromJson(raw);
      // Importa SEMPRE em quarentena e abre revisão de segurança imediatamente (ADR 012).
      final detail = await ref.read(pluginsProvider.notifier).importPlugin(pkg);
      if (mounted) {
        await showPluginReviewDialog(context: context, detail: detail);
      }
    } catch (err) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text('Erro ao importar plugin: ${describeError(err)}'),
        ),
      );
    }
  }

  Future<void> _exportPlugin(PluginSummary summary) async {
    try {
      final res = await ref
          .read(pluginsProvider.notifier)
          .exportPlugin(summary.id);
      if (!mounted) return;
      await saveOrShareBytes(
        bytes: res.bytes,
        filename:
            res.filename ?? '${summary.slug}-${summary.version}.nmplugin.json',
        mimeType: 'application/json',
        context: context,
        successMessage: 'Pacote ${summary.slug} exportado.',
      );
    } catch (err) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text('Erro ao exportar: ${describeError(err)}')),
      );
    }
  }

  /// O pacote completo do plugin; `null` quando não deu, com o motivo já dito.
  Future<PluginDetail?> _fetchDetail(PluginSummary summary) async {
    try {
      return await ref.read(pluginsProvider.notifier).fetchDetail(summary.id);
    } catch (err) {
      _showError('Erro ao abrir o plugin', err);
      return null;
    }
  }

  void _showError(String what, Object err) {
    if (!mounted) return;
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(SnackBar(content: Text('$what: ${describeError(err)}')));
  }

  Future<void> _openReview(PluginSummary summary) async {
    final detail = await _fetchDetail(summary);
    if (detail != null && mounted) {
      await showPluginReviewDialog(context: context, detail: detail);
    }
  }

  Future<void> _openEditor(PluginSummary? summary) async {
    PluginDetail? existing;
    if (summary != null) {
      existing = await _fetchDetail(summary);
      if (existing == null) return;
    }
    if (mounted) {
      await showPluginEditorDialog(context: context, existing: existing);
    }
  }

  Future<void> _openDevicesSheet(PluginSummary summary) async {
    final changed = await showPluginDevicesSheet(
      context: context,
      plugin: summary,
    );
    if (changed && mounted) {
      await ref.read(pluginsProvider.notifier).fetchLibrary();
    }
  }

  Future<void> _activatePlugin(PluginSummary summary) async {
    final step = summary.status == 'tested' ? 'promote' : 'enable';
    try {
      await ref.read(pluginsProvider.notifier).lifecycle(summary.id, step);
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text('Plugin "${summary.name}" ativado.')),
      );
    } catch (err) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text('Erro ao ativar: ${describeError(err)}')),
      );
    }
  }

  Future<void> _disablePlugin(PluginSummary summary) async {
    if (summary.installedCount > 0) {
      final ok = await showConfirmActionDialog(
        context: context,
        title: 'Desativar "${summary.name}"?',
        message:
            'Este plugin está instalado em ${countNoun(summary.installedCount, 'dispositivo', 'dispositivos')}. Desativá-lo pausa o uso em todos eles até que seja ativado novamente.',
        confirmLabel: 'Desativar',
        tone: SemanticTone.warning,
      );
      if (!ok || !mounted) return;
    }
    try {
      await ref.read(pluginsProvider.notifier).lifecycle(summary.id, 'disable');
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text('Plugin "${summary.name}" desativado.')),
      );
    } catch (err) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text('Erro ao desativar: ${describeError(err)}')),
      );
    }
  }

  Future<void> _deletePlugin(PluginSummary summary) async {
    final ok = await showConfirmActionDialog(
      context: context,
      title: 'Excluir "${summary.name}"?',
      message:
          'O plugin será removido da biblioteca e desinstalado de todos os equipamentos.',
      confirmLabel: 'Excluir',
      tone: SemanticTone.error,
    );
    if (!ok || !mounted) return;
    try {
      await ref.read(pluginsProvider.notifier).deletePlugin(summary.id);
    } catch (err) {
      _showError('Erro ao excluir', err);
    }
  }

  bool _matchesFilters(PluginSummary p) {
    if (_kindFilter == 'general' && !p.isGeneral) return false;
    if (_kindFilter == 'device' && p.isGeneral) return false;

    if (_statusFilter == 'active' && p.status != 'active') return false;
    if (_statusFilter == 'available' && !p.isNeverActivatedBuiltin) {
      return false;
    }
    if (_statusFilter == 'pending' &&
        p.status != 'quarantine' &&
        p.status != 'tested' &&
        p.status != 'draft') {
      return false;
    }
    if (_statusFilter == 'disabled' &&
        (p.status != 'disabled' || p.isNeverActivatedBuiltin)) {
      return false;
    }

    if (_query.isNotEmpty) {
      final q = _query.toLowerCase();
      return p.name.toLowerCase().contains(q) ||
          p.slug.toLowerCase().contains(q) ||
          (p.description?.toLowerCase().contains(q) ?? false) ||
          (p.deviceName?.toLowerCase().contains(q) ?? false);
    }
    return true;
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(pluginsProvider);
    final attentionCount = state.library
        .where((p) => p.status == 'quarantine' || p.status == 'tested')
        .length;

    final filtered = state.library.where(_matchesFilters).toList()
      ..sort((a, b) {
        final ra = _sortRank(a);
        final rb = _sortRank(b);
        if (ra != rb) return ra.compareTo(rb);
        return a.name.toLowerCase().compareTo(b.name.toLowerCase());
      });

    final generalPlugins = filtered
        .where((p) => p.isGeneral)
        .toList(growable: false);
    final devicePlugins = filtered
        .where((p) => p.isDeviceOnly)
        .toList(growable: false);

    final isCompact = MediaQuery.sizeOf(context).width < 680;
    const kindEntries = <(String, String)>[
      ('all', 'Todos os tipos'),
      ('general', 'Gerais'),
      ('device', 'Por dispositivo'),
    ];
    const statusEntries = <(String, String)>[
      ('all', 'Todos'),
      ('active', 'Ativos'),
      ('available', 'Disponíveis'),
      ('pending', 'Em preparo'),
      ('disabled', 'Desativados'),
    ];

    return ListView(
      padding: EdgeInsets.zero,
      children: <Widget>[
        if (isCompact) ...<Widget>[
          Row(
            children: <Widget>[
              Expanded(
                child: Text(
                  'Plugins',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: context.textTheme.titleLarge?.copyWith(
                    fontWeight: FontWeight.w800,
                  ),
                ),
              ),
              FilledButton.icon(
                style: FilledButton.styleFrom(
                  backgroundColor: context.semanticColors.plugin,
                  foregroundColor: context.semanticColors.onPlugin,
                ),
                onPressed: () => _openEditor(null),
                icon: const Icon(Icons.add, size: 18),
                label: const Text('Novo'),
              ),
              PopupMenuButton<String>(
                tooltip: 'Mais ações',
                onSelected: (cmd) {
                  if (cmd == 'import') _importPluginFile();
                },
                itemBuilder: (_) => const <PopupMenuEntry<String>>[
                  PopupMenuItem<String>(
                    value: 'import',
                    child: ListTile(
                      dense: true,
                      leading: Icon(Icons.upload_file_outlined),
                      title: Text('Importar pacote (.json)'),
                    ),
                  ),
                ],
              ),
            ],
          ),
          const SizedBox(height: 10),
          UnifiedFilterBar(
            searchController: _searchCtrl,
            searchHint: 'Buscar por nome, slug ou descrição...',
            onSearchChanged: (v) => setState(() => _query = v.trim()),
            quickChips: <Widget>[
              for (final entry in kindEntries)
                ChoiceChip(
                  label: Text(entry.$2),
                  visualDensity: VisualDensity.compact,
                  selected: _kindFilter == entry.$1,
                  onSelected: (_) => setState(() => _kindFilter = entry.$1),
                ),
              for (final entry in statusEntries.skip(1))
                ChoiceChip(
                  label: Text(entry.$2),
                  visualDensity: VisualDensity.compact,
                  selected: _statusFilter == entry.$1,
                  onSelected: (selected) => setState(
                    () => _statusFilter = selected ? entry.$1 : 'all',
                  ),
                ),
            ],
          ),
        ] else
          SearchFilterHeader(
            title: 'Plugins',
            subtitle:
                'Plugins gerais gerenciam vários dispositivos em um único aplicativo; plugins por dispositivo rodam na página de cada equipamento.',
            searchController: _searchCtrl,
            searchHint: 'Buscar por nome, slug ou descrição...',
            onSearchChanged: (v) => setState(() => _query = v.trim()),
            filters: <Widget>[
              for (final entry in kindEntries)
                ChoiceChip(
                  label: Text(entry.$2),
                  selected: _kindFilter == entry.$1,
                  onSelected: (_) => setState(() => _kindFilter = entry.$1),
                ),
              const SizedBox(width: 6),
              for (final entry in statusEntries)
                ChoiceChip(
                  label: Text(entry.$2),
                  selected: _statusFilter == entry.$1,
                  onSelected: (_) => setState(() => _statusFilter = entry.$1),
                ),
            ],
            actions: <Widget>[
              OutlinedButton.icon(
                onPressed: _importPluginFile,
                icon: const Icon(Icons.upload_file_outlined, size: 18),
                label: const Text('Importar'),
              ),
              FilledButton.icon(
                style: FilledButton.styleFrom(
                  backgroundColor: context.semanticColors.plugin,
                  foregroundColor: context.semanticColors.onPlugin,
                ),
                onPressed: () => _openEditor(null),
                icon: const Icon(Icons.add, size: 18),
                label: const Text('Novo plugin'),
              ),
            ],
          ),
        if (attentionCount > 0) ...<Widget>[
          const SizedBox(height: 12),
          NestedPanel(
            tone: SemanticTone.warning,
            child: Wrap(
              spacing: 8,
              runSpacing: 6,
              alignment: WrapAlignment.spaceBetween,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: <Widget>[
                Text(
                  '${countNoun(attentionCount, 'plugin precisa', 'plugins precisam')} de revisão de segurança ou ativação.',
                  style: const TextStyle(fontWeight: FontWeight.w600),
                ),
                TextButton(
                  onPressed: () => setState(() {
                    _kindFilter = 'all';
                    _statusFilter = 'pending';
                  }),
                  child: const Text('Ver pendentes'),
                ),
              ],
            ),
          ),
        ],
        if (state.libraryError != null || state.error != null) ...<Widget>[
          const SizedBox(height: 10),
          NestedPanel(
            tone: SemanticTone.error,
            child: Text(state.libraryError ?? state.error!),
          ),
        ],
        const SizedBox(height: 16),
        if (state.libraryLoading && state.library.isEmpty)
          const LoadingStateView(message: 'Carregando plugins...')
        else if (filtered.isEmpty)
          const EmptyStateView(
            title: 'Nenhum plugin encontrado',
            description:
                'Ajuste os filtros, crie um novo plugin ou importe um pacote .nmplugin.json.',
            icon: Icons.extension_outlined,
            tone: SemanticTone.plugin,
          )
        else ...<Widget>[
          if (generalPlugins.isNotEmpty) ...<Widget>[
            PluginKindSectionHeader(
              kind: PluginKind.general,
              count: generalPlugins.length,
            ),
            _buildGrid(context, generalPlugins),
            if (devicePlugins.isNotEmpty) const SizedBox(height: 20),
          ],
          if (devicePlugins.isNotEmpty) ...<Widget>[
            PluginKindSectionHeader(
              kind: PluginKind.device,
              count: devicePlugins.length,
            ),
            _buildGrid(context, devicePlugins),
          ],
        ],
      ],
    );
  }

  Widget _buildGrid(BuildContext context, List<PluginSummary> plugins) {
    return ResponsiveGrid(
      xs: 1,
      sm: 2,
      md: 2,
      lg: 3,
      xl: 3,
      children: plugins
          .map(
            (summary) => PluginLibraryCard(
              summary: summary,
              onManageDevices: () => _openDevicesSheet(summary),
              onOpenApp: () => context.go('/apps/${summary.id}'),
              onOpenExclusiveDevice: () {
                if (summary.deviceId != null) {
                  context.go('/devices/${summary.deviceId}?tab=plugins');
                }
              },
              onReview: () => _openReview(summary),
              onActivate: () => _activatePlugin(summary),
              onDisable: () => _disablePlugin(summary),
              onOpenCode: () => _openEditor(summary),
              onExport: () => _exportPlugin(summary),
              onDelete: () => _deletePlugin(summary),
            ),
          )
          .toList(growable: false),
    );
  }
}
