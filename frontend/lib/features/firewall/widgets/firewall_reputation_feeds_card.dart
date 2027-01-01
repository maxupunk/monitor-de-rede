import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Cartão de configuração de GeoIP (DB-IP Lite, ligado por padrão com atribuição
/// CC BY 4.0 e chave para desligar) e Listas de Reputação (ligadas por padrão).
/// Reutilizado em Configurações (`SettingsCardContribution`) e em `/firewall/alerts`.
class FirewallReputationFeedsCard extends ConsumerStatefulWidget {
  const FirewallReputationFeedsCard({super.key});

  @override
  ConsumerState<FirewallReputationFeedsCard> createState() =>
      _FirewallReputationFeedsCardState();
}

class _FirewallReputationFeedsCardState
    extends ConsumerState<FirewallReputationFeedsCard> {
  @override
  void initState() {
    super.initState();
    Future<void>.microtask(_load);
  }

  Future<void> _load() async {
    if (!mounted) return;
    final notifier = ref.read(firewallThreatsProvider.notifier);
    await Future.wait<void>(<Future<void>>[
      notifier.fetchReputationFeeds(),
      notifier.fetchGeoIpStatus(),
    ]);
  }

  @override
  Widget build(BuildContext context) {
    final threats = ref.watch(firewallThreatsProvider);
    final isAdmin = ref.watch(authProvider).isAdmin;
    final geoip = threats.geoipStatus;
    final scheme = context.colorScheme;

    return SectionCard(
      title: 'GeoIP e listas de reputação',
      subtitle:
          'Sincronizados localmente no líder com proteção anti-SSRF e fail-open offline.',
      icon: Icons.public_outlined,
      iconTone: SemanticTone.info,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          if (threats.error != null && threats.error!.isNotEmpty) ...<Widget>[
            InlineErrorPanel(message: threats.error!, onRetry: _load),
            const SizedBox(height: 12),
          ],
          // GeoIP DB-IP Lite (ligado por padrão + atribuição CC BY 4.0)
          NestedPanel(
            tone: geoip.enabled ? SemanticTone.info : null,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                Row(
                  children: <Widget>[
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: <Widget>[
                          Wrap(
                            spacing: 8,
                            runSpacing: 4,
                            crossAxisAlignment: WrapCrossAlignment.center,
                            children: <Widget>[
                              Text(
                                'Enriquecimento GeoIP (${geoip.provider})',
                                style: context.textTheme.titleSmall?.copyWith(
                                  fontWeight: FontWeight.w800,
                                ),
                              ),
                              SemanticChip(
                                label: geoip.enabled
                                    ? (geoip.available
                                          ? 'Ativo'
                                          : 'Aguardando sync')
                                    : 'Desligado',
                                tone: geoip.enabled
                                    ? (geoip.available
                                          ? SemanticTone.success
                                          : SemanticTone.warning)
                                    : SemanticTone.secondary,
                                compact: true,
                              ),
                            ],
                          ),
                          const SizedBox(height: 4),
                          Text(
                            'Resolve país e ASN 100% offline na central, sem enviar IPs da sua rede a terceiros.',
                            style: context.textTheme.bodySmall?.copyWith(
                              color: scheme.onSurfaceVariant,
                            ),
                          ),
                        ],
                      ),
                    ),
                    Switch(
                      value: geoip.enabled,
                      onChanged: (isAdmin && !threats.syncingGeoip)
                          ? (v) => ref
                                .read(firewallThreatsProvider.notifier)
                                .setGeoIpEnabled(v)
                          : null,
                    ),
                  ],
                ),
                const SizedBox(height: 8),
                Wrap(
                  spacing: 12,
                  runSpacing: 6,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  alignment: WrapAlignment.spaceBetween,
                  children: <Widget>[
                    Text(
                      geoip.attributionText.isNotEmpty
                          ? '${geoip.attributionText} · ${geoip.attributionUrl}'
                          : 'IP Geolocation by DB-IP (CC BY 4.0) · https://db-ip.com',
                      style: context.textTheme.bodySmall?.copyWith(
                        fontWeight: FontWeight.w600,
                        color: scheme.onSurfaceVariant,
                      ),
                    ),
                    if (isAdmin && geoip.enabled)
                      OutlinedButton.icon(
                        onPressed: threats.syncingGeoip
                            ? null
                            : () => ref
                                  .read(firewallThreatsProvider.notifier)
                                  .syncGeoIpNow(),
                        icon: threats.syncingGeoip
                            ? const SizedBox(
                                width: 14,
                                height: 14,
                                child: CircularProgressIndicator(
                                  strokeWidth: 2,
                                ),
                              )
                            : const Icon(Icons.sync, size: 16),
                        label: const Text('Sincronizar DB-IP'),
                      ),
                  ],
                ),
                if (geoip.lastError != null &&
                    geoip.lastError!.isNotEmpty) ...<Widget>[
                  const SizedBox(height: 6),
                  Text(
                    'Último aviso: ${geoip.lastError}',
                    style: context.textTheme.bodySmall?.copyWith(
                      color: context.semanticColors.warning,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ],
              ],
            ),
          ),
          const SizedBox(height: 14),
          Text(
            'Feeds públicos de reputação (Spamhaus DROP, FireHOL L1, Feodo, ET, Tor)',
            style: context.textTheme.titleSmall?.copyWith(
              fontWeight: FontWeight.w700,
            ),
          ),
          const SizedBox(height: 8),
          if (threats.reputationFeeds.isEmpty)
            NestedPanel(
              child: Text(
                'Nenhum feed de reputação carregado ainda. Os feeds públicos básicos são sincronizados automaticamente pelo líder.',
                style: context.textTheme.bodySmall?.copyWith(
                  color: scheme.onSurfaceVariant,
                ),
              ),
            )
          else
            Column(
              children: <Widget>[
                for (final feed in threats.reputationFeeds) ...<Widget>[
                  NestedPanel(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 12,
                      vertical: 10,
                    ),
                    child: Row(
                      children: <Widget>[
                        Expanded(
                          child: Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: <Widget>[
                              Wrap(
                                spacing: 8,
                                runSpacing: 4,
                                crossAxisAlignment: WrapCrossAlignment.center,
                                children: <Widget>[
                                  Text(
                                    feed.name,
                                    style: context.textTheme.titleSmall
                                        ?.copyWith(fontWeight: FontWeight.w700),
                                  ),
                                  SemanticChip(
                                    label:
                                        '${formatCompactCount(feed.entriesCount)} entradas',
                                    tone: feed.enabled
                                        ? SemanticTone.primary
                                        : SemanticTone.secondary,
                                    compact: true,
                                  ),
                                ],
                              ),
                              const SizedBox(height: 2),
                              Text(
                                feed.lastSyncedAt != null
                                    ? 'Sincronizado ${formatRelativeTime(feed.lastSyncedAt)}'
                                    : 'Aguardando primeira sincronização',
                                style: context.textTheme.bodySmall?.copyWith(
                                  color: scheme.onSurfaceVariant,
                                ),
                              ),
                              if (feed.lastError != null &&
                                  feed.lastError!.isNotEmpty)
                                Text(
                                  feed.lastError!,
                                  style: context.textTheme.bodySmall?.copyWith(
                                    color: context.semanticColors.error,
                                  ),
                                ),
                            ],
                          ),
                        ),
                        if (isAdmin)
                          IconButton(
                            tooltip: 'Sincronizar agora',
                            onPressed: threats.syncingFeedId == feed.id
                                ? null
                                : () => ref
                                      .read(firewallThreatsProvider.notifier)
                                      .syncReputationFeed(feed.id),
                            icon: threats.syncingFeedId == feed.id
                                ? const SizedBox(
                                    width: 16,
                                    height: 16,
                                    child: CircularProgressIndicator(
                                      strokeWidth: 2,
                                    ),
                                  )
                                : const Icon(Icons.sync, size: 18),
                          ),
                        Switch(
                          value: feed.enabled,
                          onChanged: (isAdmin && !threats.actionLoading)
                              ? (v) => ref
                                    .read(firewallThreatsProvider.notifier)
                                    .toggleReputationFeed(feed.id, v)
                              : null,
                        ),
                      ],
                    ),
                  ),
                  const SizedBox(height: 8),
                ],
              ],
            ),
        ],
      ),
    );
  }
}
