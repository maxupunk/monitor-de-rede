import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/plugin_presentation.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/providers/plugins_provider.dart';
import 'package:netmonitor_app/features/plugins/utils/plugin_settings_logic.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_kind_widgets.dart';
import 'package:netmonitor_app/shared/device_access/device_access.dart'
    hide CredentialView;
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Abre o painel unificado para instalar ou desinstalar qualquer plugin
/// (geral/multi-dispositivo ou por dispositivo/individual) diretamente a partir
/// da Central de Plugins.
Future<bool> showPluginDevicesSheet({
  required BuildContext context,
  required PluginSummary plugin,
}) async {
  final changed = await showAdaptiveFormSheet<bool>(
    context: context,
    title: 'Instalar em dispositivos · ${plugin.name}',
    subtitle: plugin.isGeneral
        ? 'Plugin geral: os dispositivos instalados passam a fazer parte do aplicativo.'
        : 'Plugin por dispositivo: fica disponível na aba Plugins de cada equipamento escolhido.',
    maxWidth: 620,
    builder: (_) => PluginDevicesSheet(pluginId: plugin.id),
  );
  return changed == true;
}

/// Conteúdo adaptativo Material Design 3 para gerenciar em quais dispositivos
/// um plugin está instalado.
class PluginDevicesSheet extends ConsumerStatefulWidget {
  const PluginDevicesSheet({super.key, required this.pluginId});

  final int pluginId;

  @override
  ConsumerState<PluginDevicesSheet> createState() => _PluginDevicesSheetState();
}

class _PluginDevicesSheetState extends ConsumerState<PluginDevicesSheet> {
  final _searchCtrl = TextEditingController();
  PluginDevicesView? _view;
  bool _loading = true;
  bool _activating = false;
  bool _changed = false;
  int? _busyDeviceId;
  final Set<int> _identifyingIds = <int>{};
  String _query = '';
  String? _error;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(_load);
  }

  @override
  void dispose() {
    _searchCtrl.dispose();
    super.dispose();
  }

  Future<void> _load() async {
    if (!mounted) return;
    setState(() {
      _loading = true;
      _error = null;
    });
    try {
      final view = await ref
          .read(pluginsProvider.notifier)
          .fetchPluginDevices(widget.pluginId);
      if (!mounted) return;
      setState(() {
        _view = view;
        _loading = false;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _loading = false;
        _error = describeError(
          err,
          fallback: 'Não foi possível carregar os dispositivos.',
        );
      });
    }
  }

  Future<void> _installOn(PluginDeviceTarget target) async {
    setState(() {
      _busyDeviceId = target.deviceId;
      _error = null;
    });
    try {
      await ref
          .read(pluginsProvider.notifier)
          .installPlugin(target.deviceId, widget.pluginId);
      _changed = true;
      await _load();
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text('Instalado em "${target.deviceName}".')),
        );
      }
    } catch (err) {
      if (!mounted) return;
      setState(() => _error = describeError(err));
    } finally {
      if (mounted) setState(() => _busyDeviceId = null);
    }
  }

  Future<void> _uninstallFrom(PluginDeviceTarget target) async {
    setState(() {
      _busyDeviceId = target.deviceId;
      _error = null;
    });
    try {
      await ref
          .read(pluginsProvider.notifier)
          .uninstallPlugin(target.deviceId, widget.pluginId);
      _changed = true;
      await _load();
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text('Desinstalado de "${target.deviceName}".')),
        );
      }
    } catch (err) {
      if (!mounted) return;
      setState(() => _error = describeError(err));
    } finally {
      if (mounted) setState(() => _busyDeviceId = null);
    }
  }

  Future<void> _detectTarget(PluginDeviceTarget target) async {
    setState(() {
      _identifyingIds.add(target.deviceId);
      _error = null;
    });
    try {
      final updated = await ref
          .read(pluginsProvider.notifier)
          .identifyPluginDevices(
            widget.pluginId,
            deviceIds: <int>[target.deviceId],
          );
      if (!mounted) return;
      setState(() => _view = updated);
    } catch (err) {
      if (!mounted) return;
      setState(
        () => _error = 'Falha ao detectar sistema: ${describeError(err)}',
      );
    } finally {
      if (mounted) {
        setState(() => _identifyingIds.remove(target.deviceId));
      }
    }
  }

  Future<void> _activateInLibrary(PluginSummary plugin) async {
    setState(() {
      _activating = true;
      _error = null;
    });
    try {
      final step = plugin.status == 'tested' ? 'promote' : 'enable';
      await ref.read(pluginsProvider.notifier).lifecycle(plugin.id, step);
      _changed = true;
      await _load();
    } catch (err) {
      if (!mounted) return;
      setState(() => _error = describeError(err));
    } finally {
      if (mounted) setState(() => _activating = false);
    }
  }

  bool _matchesQuery(PluginDeviceTarget target) {
    if (_query.isEmpty) return true;
    final q = _query.toLowerCase();
    return target.deviceName.toLowerCase().contains(q) ||
        target.ipAddress.toLowerCase().contains(q) ||
        target.platform.toLowerCase().contains(q);
  }

  @override
  Widget build(BuildContext context) {
    if (_loading && _view == null) {
      return const LoadingStateView(
        message: 'Carregando dispositivos compatíveis...',
      );
    }
    final view = _view;
    if (view == null) {
      return ErrorStateView(
        message: _error ?? 'Não foi possível carregar os dispositivos.',
        retryLabel: 'Tentar de novo',
        onRetry: _load,
      );
    }

    final plugin = view.plugin;
    final router = GoRouter.maybeOf(context);
    final totalDevices = view.installed.length + view.available.length;
    final installed = view.installed
        .where(_matchesQuery)
        .toList(growable: false);
    final compatible = view.compatibleAvailable
        .where(_matchesQuery)
        .toList(growable: false);
    final incompatible = view.incompatibleAvailable
        .where(_matchesQuery)
        .toList(growable: false);

    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Wrap(
          spacing: 8,
          runSpacing: 6,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: <Widget>[
            PluginKindChips(summary: plugin),
            SemanticChip(
              label: countNoun(
                view.installed.length,
                'instalado',
                'instalados',
              ),
              tone: view.installed.isEmpty
                  ? SemanticTone.info
                  : SemanticTone.success,
              compact: true,
            ),
          ],
        ),
        const SizedBox(height: 10),
        if (plugin.status == 'disabled') ...<Widget>[
          NestedPanel(
            tone: SemanticTone.info,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                Text(
                  plugin.isGeneral
                      ? 'Ao instalar no primeiro dispositivo, este plugin geral é ativado automaticamente e aparece em Aplicativos.'
                      : 'Ao instalar no primeiro dispositivo, este plugin é ativado automaticamente na biblioteca.',
                  style: context.textTheme.bodySmall,
                ),
                if (plugin.isGeneral) ...<Widget>[
                  const SizedBox(height: 8),
                  Align(
                    alignment: Alignment.centerRight,
                    child: OutlinedButton.icon(
                      onPressed: _activating
                          ? null
                          : () => _activateInLibrary(plugin),
                      icon: const Icon(Icons.power_settings_new, size: 16),
                      label: Text(
                        _activating
                            ? 'Ativando...'
                            : 'Ativar aplicativo sem instalar',
                      ),
                    ),
                  ),
                ],
              ],
            ),
          ),
          const SizedBox(height: 10),
        ] else if (plugin.opensApp && router != null) ...<Widget>[
          NestedPanel(
            tone: SemanticTone.plugin,
            child: Wrap(
              spacing: 8,
              runSpacing: 8,
              alignment: WrapAlignment.spaceBetween,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: <Widget>[
                const Text(
                  'Este plugin tem painel centralizado em Aplicativos.',
                  style: TextStyle(fontWeight: FontWeight.w600),
                ),
                FilledButton.icon(
                  style: FilledButton.styleFrom(
                    backgroundColor: context.semanticColors.plugin,
                    foregroundColor: context.semanticColors.onPlugin,
                    visualDensity: VisualDensity.compact,
                  ),
                  onPressed: () {
                    Navigator.of(context).pop(_changed);
                    router.go('/apps/${plugin.id}');
                  },
                  icon: const Icon(Icons.apps, size: 16),
                  label: const Text('Abrir aplicativo'),
                ),
              ],
            ),
          ),
          const SizedBox(height: 10),
        ],
        if (_error != null) ...<Widget>[
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
          const SizedBox(height: 10),
        ],
        if (totalDevices > 5) ...<Widget>[
          TextField(
            controller: _searchCtrl,
            onChanged: (v) => setState(() => _query = v.trim()),
            decoration: InputDecoration(
              hintText: 'Buscar dispositivo por nome, IP ou sistema...',
              prefixIcon: const Icon(Icons.search, size: 18),
              suffixIcon: _query.isNotEmpty
                  ? IconButton(
                      tooltip: 'Limpar busca',
                      icon: const Icon(Icons.clear, size: 18),
                      onPressed: () {
                        _searchCtrl.clear();
                        setState(() => _query = '');
                      },
                    )
                  : null,
            ),
          ),
          const SizedBox(height: 12),
        ],
        if (totalDevices == 0)
          EmptyStateView(
            title: 'Nenhum dispositivo cadastrado',
            description:
                'Cadastre um dispositivo com IP para instalar este plugin.',
            icon: Icons.devices_outlined,
            tone: SemanticTone.plugin,
            action: router != null
                ? FilledButton.icon(
                    style: FilledButton.styleFrom(
                      backgroundColor: context.semanticColors.plugin,
                      foregroundColor: context.semanticColors.onPlugin,
                    ),
                    onPressed: () {
                      Navigator.of(context).pop(_changed);
                      router.go('/devices');
                    },
                    icon: const Icon(Icons.add_circle_outline, size: 18),
                    label: const Text('Cadastrar dispositivo'),
                  )
                : null,
          )
        else ...<Widget>[
          if (installed.isNotEmpty) ...<Widget>[
            _buildSectionTitle(
              context,
              'Instalados (${installed.length})',
              SemanticTone.success,
            ),
            const SizedBox(height: 8),
            for (var i = 0; i < installed.length; i++) ...<Widget>[
              if (i > 0) const SizedBox(height: 8),
              _buildInstalledCard(context, installed[i], router),
            ],
            const SizedBox(height: 14),
          ],
          if (compatible.isNotEmpty) ...<Widget>[
            _buildSectionTitle(
              context,
              'Disponíveis para instalar (${compatible.length})',
              plugin.isGeneral ? SemanticTone.plugin : SemanticTone.info,
            ),
            const SizedBox(height: 8),
            for (var i = 0; i < compatible.length; i++) ...<Widget>[
              if (i > 0) const SizedBox(height: 8),
              _buildAvailableCard(context, plugin, compatible[i]),
            ],
          ] else if (installed.isEmpty && incompatible.isEmpty)
            EmptyStateView(
              title: 'Nenhum dispositivo encontrado',
              description: 'Nenhum dispositivo corresponde à busca "$_query".',
              icon: Icons.search_off,
              tone: SemanticTone.plugin,
            )
          else if (compatible.isEmpty && _query.isEmpty)
            NestedPanel(
              tone: SemanticTone.info,
              child: Text(
                installed.isNotEmpty
                    ? 'Todos os dispositivos compatíveis já possuem este plugin instalado.'
                    : 'Nenhum dispositivo compatível pronto para instalação.',
                style: context.textTheme.bodySmall,
              ),
            ),
          if (incompatible.isNotEmpty) ...<Widget>[
            const SizedBox(height: 14),
            NestedPanel(
              padding: EdgeInsets.zero,
              child: Material(
                type: MaterialType.transparency,
                child: ExpansionTile(
                  title: Text('Incompatíveis (${incompatible.length})'),
                  childrenPadding: const EdgeInsets.fromLTRB(12, 0, 12, 12),
                  children: <Widget>[
                    for (var i = 0; i < incompatible.length; i++) ...<Widget>[
                      if (i > 0) const SizedBox(height: 8),
                      _buildIncompatibleRow(context, incompatible[i]),
                    ],
                  ],
                ),
              ),
            ),
          ],
        ],
        const SizedBox(height: 14),
        Align(
          alignment: Alignment.centerRight,
          child: TextButton(
            onPressed: () => Navigator.of(context).pop(_changed),
            child: const Text('Fechar'),
          ),
        ),
      ],
    );
  }

  Widget _buildSectionTitle(
    BuildContext context,
    String title,
    SemanticTone tone,
  ) {
    final pair = context.semanticColors.resolve(tone, context.colorScheme);
    return Row(
      children: <Widget>[
        Container(
          width: 4,
          height: 16,
          decoration: BoxDecoration(
            color: pair.foreground,
            borderRadius: BorderRadius.circular(2),
          ),
        ),
        const SizedBox(width: 8),
        Text(
          title,
          style: context.textTheme.titleSmall?.copyWith(
            fontWeight: FontWeight.w800,
          ),
        ),
      ],
    );
  }

  Widget _buildInstalledCard(
    BuildContext context,
    PluginDeviceTarget target,
    GoRouter? router,
  ) {
    final compat = compatPresentation(target.compatibility);
    final isBusy = _busyDeviceId == target.deviceId;
    final subtitleParts = <String>[
      if (target.ipAddress.trim().isNotEmpty) target.ipAddress.trim(),
      if (target.platform.isNotEmpty && target.platform != 'unknown')
        target.platform,
      if (target.firmware != null && target.firmware!.trim().isNotEmpty)
        target.firmware!.trim(),
    ];

    return NestedPanel(
      padding: const EdgeInsets.all(12),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Row(
            children: <Widget>[
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Text(
                      target.deviceName,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.textTheme.titleSmall?.copyWith(
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    if (subtitleParts.isNotEmpty)
                      Text(
                        subtitleParts.join(' · '),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: context.textTheme.labelSmall?.copyWith(
                          color: context.colorScheme.onSurfaceVariant,
                        ),
                      ),
                  ],
                ),
              ),
              const SizedBox(width: 8),
              SemanticChip(
                label: compat.label,
                tone: compat.tone,
                compact: true,
              ),
            ],
          ),
          if (!target.credentialsReady) ...<Widget>[
            const SizedBox(height: 8),
            NestedPanel(
              tone: SemanticTone.warning,
              padding: const EdgeInsets.all(8),
              child: Text(
                'Falta configurar o acesso ${target.missingTransport?.toUpperCase() ?? ''} neste dispositivo.',
                style: context.textTheme.bodySmall,
              ),
            ),
          ],
          const SizedBox(height: 10),
          SymmetricalActionBar(
            children: <Widget>[
              if (!target.credentialsReady)
                FilledButton.icon(
                  style: FilledButton.styleFrom(
                    backgroundColor: context.semanticColors.plugin,
                    foregroundColor: context.semanticColors.onPlugin,
                    visualDensity: VisualDensity.compact,
                    padding: const EdgeInsets.symmetric(
                      horizontal: 10,
                      vertical: 8,
                    ),
                  ),
                  onPressed: _busyDeviceId != null
                      ? null
                      : () async {
                          final ok = await showDeviceAccessDialog(
                            context: context,
                            ref: ref,
                            deviceId: target.deviceId,
                            deviceName: target.deviceName,
                            platformHint: target.platform,
                            lockedTransport: target.missingTransport,
                          );
                          if (ok) await _load();
                        },
                  icon: const Icon(Icons.vpn_key_outlined, size: 16),
                  label: const Text(
                    'Configurar acesso',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
              if (router != null)
                FilledButton.tonalIcon(
                  style: FilledButton.styleFrom(
                    visualDensity: VisualDensity.compact,
                    padding: const EdgeInsets.symmetric(
                      horizontal: 10,
                      vertical: 8,
                    ),
                  ),
                  onPressed: _busyDeviceId != null
                      ? null
                      : () {
                          Navigator.of(context).pop(_changed);
                          router.go('/devices/${target.deviceId}?tab=plugins');
                        },
                  icon: const Icon(Icons.open_in_new, size: 16),
                  label: const Text(
                    'Abrir dispositivo',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
              OutlinedButton.icon(
                style: OutlinedButton.styleFrom(
                  foregroundColor: context.colorScheme.error,
                  side: BorderSide(color: context.colorScheme.error),
                  visualDensity: VisualDensity.compact,
                  padding: const EdgeInsets.symmetric(
                    horizontal: 10,
                    vertical: 8,
                  ),
                ),
                onPressed: _busyDeviceId != null
                    ? null
                    : () => _uninstallFrom(target),
                icon: isBusy
                    ? const SizedBox(
                        width: 14,
                        height: 14,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.delete_outline, size: 16),
                label: Text(
                  isBusy ? 'Removendo...' : 'Desinstalar',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _buildAvailableCard(
    BuildContext context,
    PluginSummary plugin,
    PluginDeviceTarget target,
  ) {
    final compat = compatPresentation(target.compatibility);
    final isInstalling = _busyDeviceId == target.deviceId;
    final isDetecting = _identifyingIds.contains(target.deviceId);
    final busy = isDetecting || _busyDeviceId != null;
    final statusMsg = formatCandidateStatusMessage(target.asCandidate());
    final installLabel = plugin.status == 'disabled'
        ? 'Ativar e instalar'
        : 'Instalar';

    return NestedPanel(
      padding: const EdgeInsets.all(12),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Row(
            children: <Widget>[
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Text(
                      target.deviceName,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.textTheme.titleSmall?.copyWith(
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    if (target.ipAddress.trim().isNotEmpty)
                      Text(
                        target.ipAddress.trim(),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: context.textTheme.labelSmall?.copyWith(
                          fontFamily: 'monospace',
                          color: context.colorScheme.onSurfaceVariant,
                        ),
                      ),
                  ],
                ),
              ),
              const SizedBox(width: 8),
              SemanticChip(
                label: compat.label,
                tone: compat.tone,
                compact: true,
              ),
            ],
          ),
          const SizedBox(height: 6),
          Text(
            statusMsg,
            style: context.textTheme.bodySmall?.copyWith(
              color: context.colorScheme.onSurfaceVariant,
            ),
          ),
          const SizedBox(height: 10),
          SymmetricalActionBar(
            children: <Widget>[
              if (target.compatibility == 'possible')
                FilledButton.tonalIcon(
                  style: FilledButton.styleFrom(
                    visualDensity: VisualDensity.compact,
                    padding: const EdgeInsets.symmetric(
                      horizontal: 10,
                      vertical: 8,
                    ),
                  ),
                  onPressed: busy ? null : () => _detectTarget(target),
                  icon: isDetecting
                      ? const SizedBox(
                          width: 14,
                          height: 14,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        )
                      : const Icon(Icons.radar, size: 16),
                  label: const Text(
                    'Detectar sistema',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
              FilledButton.icon(
                style: FilledButton.styleFrom(
                  backgroundColor: context.semanticColors.plugin,
                  foregroundColor: context.semanticColors.onPlugin,
                  visualDensity: VisualDensity.compact,
                  padding: const EdgeInsets.symmetric(
                    horizontal: 10,
                    vertical: 8,
                  ),
                ),
                onPressed: busy ? null : () => _installOn(target),
                icon: isInstalling
                    ? SizedBox(
                        width: 14,
                        height: 14,
                        child: CircularProgressIndicator(
                          strokeWidth: 2,
                          color: context.semanticColors.onPlugin,
                        ),
                      )
                    : const Icon(Icons.download_outlined, size: 16),
                label: Text(
                  isInstalling ? 'Instalando...' : installLabel,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _buildIncompatibleRow(
    BuildContext context,
    PluginDeviceTarget target,
  ) {
    final isDetecting = _identifyingIds.contains(target.deviceId);
    final reasons = cleanPluginReasonMessages(target.reasons).join(' · ');
    return NestedPanel(
      padding: const EdgeInsets.all(10),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.center,
        children: <Widget>[
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Text(
                  target.deviceName,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: context.textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w700,
                  ),
                ),
                if (reasons.isNotEmpty)
                  Text(
                    reasons,
                    style: context.textTheme.bodySmall?.copyWith(
                      color: context.colorScheme.onSurfaceVariant,
                    ),
                  ),
              ],
            ),
          ),
          const SizedBox(width: 8),
          OutlinedButton.icon(
            style: OutlinedButton.styleFrom(
              visualDensity: VisualDensity.compact,
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
            ),
            onPressed: isDetecting ? null : () => _detectTarget(target),
            icon: isDetecting
                ? const SizedBox(
                    width: 14,
                    height: 14,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  )
                : const Icon(Icons.radar, size: 15),
            label: const Text('Detectar'),
          ),
        ],
      ),
    );
  }
}
