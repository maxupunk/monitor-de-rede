import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/utils/plugin_presentation.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_hub_logic.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Aviso informativo de alto contraste para ações restritas a administradores
/// (AGENTS.md §12 — legível em tema claro e escuro, sem cinza desbotado).
class WifiAdminNoticePanel extends StatelessWidget {
  const WifiAdminNoticePanel({super.key, required this.message});

  final String message;

  @override
  Widget build(BuildContext context) {
    return NestedPanel(
      tone: SemanticTone.info,
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Icon(
            Icons.info_outline,
            size: 18,
            color: context.semanticColors.info,
          ),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              message,
              style: context.textTheme.bodyMedium?.copyWith(
                color: context.colorScheme.onSurface,
                fontWeight: FontWeight.w500,
              ),
            ),
          ),
        ],
      ),
    );
  }
}

/// Painel reutilizável de provedores Wi-Fi inativos (DRY entre estado vazio
/// principal e aba "APs e Redes").
///
/// Usa exclusivamente `pluginStatusPresentation(source.status)` para rótulo e
/// tom semântico (ex.: `quarantine` em `SemanticTone.error`) e cor fixa
/// `SemanticTone.plugin` nos controles de plugin.
class WifiInactiveSourcesPanel extends ConsumerStatefulWidget {
  const WifiInactiveSourcesPanel({
    super.key,
    required this.entries,
    required this.canManagePlugins,
    this.showPrimaryActions = false,
  });

  final List<WifiHubSourceEntry> entries;
  final bool canManagePlugins;
  final bool showPrimaryActions;

  @override
  ConsumerState<WifiInactiveSourcesPanel> createState() =>
      _WifiInactiveSourcesPanelState();
}

class _WifiInactiveSourcesPanelState
    extends ConsumerState<WifiInactiveSourcesPanel> {
  String? _activatingSourceId;

  Future<void> _activateEntry(WifiHubSourceEntry entry) async {
    final activator = entry.provider.activateSource;
    if (activator == null || _activatingSourceId != null) return;
    setState(() => _activatingSourceId = entry.source.id);
    try {
      await activator(context, ref, entry.source);
    } finally {
      if (mounted) setState(() => _activatingSourceId = null);
    }
  }

  @override
  Widget build(BuildContext context) {
    final semantics = context.semanticColors;
    final router = GoRouter.maybeOf(context);
    final entries = widget.entries;
    final activatable = entries
        .where(
          (e) =>
              e.source.canActivateInline && e.provider.activateSource != null,
        )
        .toList(growable: false);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        for (var i = 0; i < entries.length; i++) ...<Widget>[
          if (i > 0) const SizedBox(height: 8),
          Builder(
            builder: (_) {
              final entry = entries[i];
              final statusPres = pluginStatusPresentation(entry.source.status);
              final canActivate =
                  widget.canManagePlugins &&
                  entry.source.canActivateInline &&
                  entry.provider.activateSource != null;
              final isActivating = _activatingSourceId == entry.source.id;
              return ChoiceCard(
                title: entry.source.name,
                subtitle: entry.source.description,
                icon: entry.source.icon,
                tone: SemanticTone.plugin,
                badge: statusPres.label,
                badgeTone: statusPres.tone,
                trailing: canActivate
                    ? FilledButton.icon(
                        style: FilledButton.styleFrom(
                          backgroundColor: semantics.plugin,
                          foregroundColor: semantics.onPlugin,
                          visualDensity: VisualDensity.compact,
                        ),
                        onPressed: _activatingSourceId != null
                            ? null
                            : () => _activateEntry(entry),
                        icon: isActivating
                            ? SizedBox(
                                width: 14,
                                height: 14,
                                child: CircularProgressIndicator(
                                  strokeWidth: 2,
                                  color: semantics.onPlugin,
                                ),
                              )
                            : const Icon(Icons.power_settings_new, size: 16),
                        label: const Text('Ativar'),
                      )
                    : null,
                onTap: widget.canManagePlugins
                    ? () {
                        if (canActivate) {
                          _activateEntry(entry);
                        } else {
                          router?.go('/plugins');
                        }
                      }
                    : null,
              );
            },
          ),
        ],
        if (widget.showPrimaryActions) ...<Widget>[
          const SizedBox(height: 14),
          if (widget.canManagePlugins)
            SymmetricalActionBar(
              children: <Widget>[
                if (activatable.length == 1)
                  FilledButton.icon(
                    style: FilledButton.styleFrom(
                      backgroundColor: semantics.plugin,
                      foregroundColor: semantics.onPlugin,
                    ),
                    onPressed: _activatingSourceId != null
                        ? null
                        : () => _activateEntry(activatable.first),
                    icon: const Icon(Icons.power_settings_new, size: 18),
                    label: Text(
                      'Ativar ${activatable.first.source.name}',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                if (router != null)
                  OutlinedButton.icon(
                    style: OutlinedButton.styleFrom(
                      foregroundColor: semantics.plugin,
                      side: BorderSide(color: semantics.plugin),
                    ),
                    onPressed: () => router.go('/plugins'),
                    icon: const Icon(Icons.extension_outlined, size: 18),
                    label: const Text(
                      'Biblioteca de Plugins',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
              ],
            )
          else
            const WifiAdminNoticePanel(
              message:
                  'Peça a um administrador para ativar um provedor Wi-Fi na Biblioteca de Plugins.',
            ),
        ] else if (!widget.canManagePlugins) ...<Widget>[
          const SizedBox(height: 12),
          const WifiAdminNoticePanel(
            message:
                'Peça a um administrador para ativar outros provedores Wi-Fi na Biblioteca de Plugins.',
          ),
        ],
      ],
    );
  }
}
