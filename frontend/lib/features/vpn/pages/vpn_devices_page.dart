import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/vpn/models/vpn_models.dart';
import 'package:netmonitor_app/features/vpn/pages/vpn_layout.dart';
import 'package:netmonitor_app/features/vpn/providers/vpn_provider.dart';
import 'package:netmonitor_app/features/vpn/widgets/vpn_peer_access.dart';
import 'package:netmonitor_app/features/vpn/widgets/vpn_peer_actions.dart';
import 'package:netmonitor_app/features/vpn/widgets/vpn_peer_wizard.dart';
import 'package:netmonitor_app/features/vpn/widgets/vpn_script_viewer.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Página `/vpn/devices` — Lista de peers WireGuard atualizada ao vivo via SSE (`vpn:peers_updated`).
class VpnDevicesPage extends ConsumerStatefulWidget {
  const VpnDevicesPage({super.key});

  @override
  ConsumerState<VpnDevicesPage> createState() => _VpnDevicesPageState();
}

class _VpnDevicesPageState extends ConsumerState<VpnDevicesPage>
    with VpnPeerActions<VpnDevicesPage> {
  final _searchCtrl = TextEditingController();
  String _query = '';
  VpnConnectionStatus? _statusFilter;

  /// Só os desativados e vencidos.
  bool _suspendedOnly = false;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _load();
    });
  }

  Future<void> _load() async {
    final notifier = ref.read(vpnProvider.notifier);
    // Um depois do outro: o começo de uma leitura limpa o erro da outra.
    await notifier.fetchServer();
    if (!mounted) return;
    if (ref.read(vpnProvider).error == null) await notifier.fetchPeers();
    // Com a lista de antes na tela, só este aviso diz que ela não é a atual.
    if (mounted && ref.read(vpnProvider).peersLoaded) showVpnError();
  }

  @override
  void dispose() {
    _searchCtrl.dispose();
    super.dispose();
  }

  Future<void> _addPeer() async {
    final notifier = ref.read(vpnProvider.notifier);
    final artifact = await showVpnPeerWizard(context: context);
    if (artifact == null) return;
    if (!mounted) {
      notifier.clearLastArtifact();
      return;
    }
    await showVpnScriptViewer(context: context, ref: ref, artifact: artifact);
  }

  Future<void> _renamePeer(VpnPeer peer) async {
    final newName = await showDialog<String>(
      context: context,
      builder: (_) => _RenamePeerDialog(initialName: peer.displayName),
    );
    if (!mounted ||
        newName == null ||
        newName.isEmpty ||
        newName == peer.displayName) {
      return;
    }
    final ok = await ref
        .read(vpnProvider.notifier)
        .renamePeer(peer.id, newName);
    if (!mounted) return;
    if (!ok) {
      showVpnError();
      return;
    }
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(const SnackBar(content: Text('Dispositivo renomeado.')));
  }

  @override
  Widget build(BuildContext context) {
    final vpn = ref.watch(vpnProvider);
    final auth = ref.watch(authProvider);
    final canWrite = auth.canWriteIn(ProductArea.vpn);
    final scheme = context.colorScheme;

    final filtered = vpn.peers
        .where((peer) {
          if (_suspendedOnly && peer.isActive) return false;
          if (_statusFilter != null &&
              (!peer.isActive || peer.connectionStatus != _statusFilter)) {
            return false;
          }
          if (_query.isNotEmpty) {
            final q = _query.toLowerCase();
            final match =
                peer.displayName.toLowerCase().contains(q) ||
                peer.ipAddress.toLowerCase().contains(q) ||
                peer.deviceProfile.toLowerCase().contains(q);
            if (!match) return false;
          }
          return true;
        })
        .toList(growable: false);

    return VpnLayout(
      activeTab: 'devices',
      slivers: <Widget>[
        SliverToBoxAdapter(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              const VpnServerHealthNotice(),
              if (vpn.serverState != null && !vpn.isConfigured) ...<Widget>[
                NestedPanel(
                  tone: SemanticTone.info,
                  child: Wrap(
                    spacing: 8,
                    runSpacing: 6,
                    alignment: WrapAlignment.spaceBetween,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    children: <Widget>[
                      const Text(
                        'Configure o servidor VPN antes de adicionar dispositivos.',
                      ),
                      TextButton(
                        onPressed: () => context.go('/vpn'),
                        child: const Text('Configurar servidor'),
                      ),
                    ],
                  ),
                ),
                const SizedBox(height: 12),
              ],
              UnifiedFilterBar(
                searchController: _searchCtrl,
                searchHint: 'Buscar por nome, IP ou perfil...',
                onSearchChanged: (value) =>
                    setState(() => _query = value.trim()),
                trailingActions: <Widget>[
                  if (canWrite)
                    MediaQuery.sizeOf(context).width < 520
                        ? IconButton.filled(
                            tooltip: 'Adicionar dispositivo',
                            onPressed: vpn.isConfigured ? _addPeer : null,
                            icon: const Icon(Icons.add),
                          )
                        : FilledButton.icon(
                            onPressed: vpn.isConfigured ? _addPeer : null,
                            icon: const Icon(Icons.add),
                            label: const Text('Adicionar dispositivo'),
                          ),
                ],
                quickChips: <Widget>[
                  FilterChip(
                    label: const Text('Todos'),
                    visualDensity: VisualDensity.compact,
                    selected: _statusFilter == null && !_suspendedOnly,
                    onSelected: (_) => setState(() {
                      _statusFilter = null;
                      _suspendedOnly = false;
                    }),
                  ),
                  for (final status in VpnConnectionStatus.values)
                    FilterChip(
                      label: Text(status.label),
                      visualDensity: VisualDensity.compact,
                      selected: _statusFilter == status,
                      onSelected: (selected) => setState(() {
                        _statusFilter = selected ? status : null;
                        _suspendedOnly = false;
                      }),
                    ),
                  FilterChip(
                    label: const Text('Desativados e vencidos'),
                    visualDensity: VisualDensity.compact,
                    selected: _suspendedOnly,
                    onSelected: (selected) => setState(() {
                      _statusFilter = null;
                      _suspendedOnly = selected;
                    }),
                  ),
                ],
              ),
              const SizedBox(height: 12),
            ],
          ),
        ),
        if (!vpn.peersLoaded && vpn.peers.isEmpty && vpn.error != null)
          SliverFillRemaining(
            hasScrollBody: false,
            child: ErrorStateView(message: vpn.error!, onRetry: _load),
          )
        else if (!vpn.peersLoaded && vpn.peers.isEmpty)
          const SliverFillRemaining(
            hasScrollBody: false,
            child: LoadingStateView(message: 'Carregando dispositivos VPN...'),
          )
        else if (filtered.isEmpty)
          SliverFillRemaining(
            hasScrollBody: false,
            child: EmptyStateView(
              title: vpn.peers.isEmpty
                  ? 'Nenhum dispositivo na VPN'
                  : 'Nenhum dispositivo encontrado',
              description: vpn.peers.isEmpty
                  ? 'Adicione equipamentos, servidores remotos ou celulares para conectar pelo WireGuard.'
                  : 'Ajuste os filtros de busca para ver outros peers.',
              icon: Icons.vpn_key_off_outlined,
              action: canWrite && vpn.isConfigured && vpn.peers.isEmpty
                  ? FilledButton.icon(
                      onPressed: _addPeer,
                      icon: const Icon(Icons.add),
                      label: const Text('Adicionar dispositivo'),
                    )
                  : null,
            ),
          )
        else
          SliverList.separated(
            itemCount: filtered.length,
            separatorBuilder: (_, _) => const SizedBox(height: 10),
            itemBuilder: (context, index) {
              final peer = filtered[index];
              final busy = busyPeerId != null;
              final supportsQr = vpnProfileSupportsQrCode(
                peer.deviceProfile,
                vpn.profiles,
              );
              final lastActivity = peer.lastSeenAt ?? peer.lastHandshakeAt;
              return SectionCard(
                padding: const EdgeInsets.all(14),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: <Widget>[
                    Row(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: <Widget>[
                        Container(
                          width: 40,
                          height: 40,
                          decoration: BoxDecoration(
                            color: scheme.primaryContainer,
                            borderRadius: BorderRadius.circular(10),
                          ),
                          child: Icon(
                            vpnProfileIconData(
                              peer.deviceProfile,
                              vpn.profiles,
                            ),
                            color: scheme.onPrimaryContainer,
                          ),
                        ),
                        const SizedBox(width: 12),
                        Expanded(
                          child: Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: <Widget>[
                              Wrap(
                                spacing: 8,
                                runSpacing: 4,
                                crossAxisAlignment: WrapCrossAlignment.center,
                                children: <Widget>[
                                  InkWell(
                                    onTap: () => context.go(
                                      '/devices/${peer.deviceId}?tab=vpn',
                                    ),
                                    child: Text(
                                      peer.displayName,
                                      style: context.textTheme.titleSmall
                                          ?.copyWith(
                                            fontWeight: FontWeight.w700,
                                            color: scheme.primary,
                                          ),
                                    ),
                                  ),
                                  VpnPeerStatusChips(peer: peer),
                                ],
                              ),
                              const SizedBox(height: 4),
                              Wrap(
                                spacing: 12,
                                runSpacing: 4,
                                children: <Widget>[
                                  Text(
                                    vpnProfileLabel(
                                      peer.deviceProfile,
                                      vpn.profiles,
                                    ),
                                    style: context.textTheme.bodySmall
                                        ?.copyWith(
                                          color: scheme.onSurfaceVariant,
                                        ),
                                  ),
                                  Text(
                                    peer.ipAddress,
                                    style: context.textTheme.bodySmall
                                        ?.copyWith(
                                          fontFamily: 'monospace',
                                          fontWeight: FontWeight.w600,
                                        ),
                                  ),
                                  Tooltip(
                                    message:
                                        'Handshake: ${formatDateTime(peer.lastHandshakeAt)}',
                                    child: Text(
                                      'Atividade: ${formatRelativeTime(lastActivity)}',
                                      style: context.textTheme.bodySmall
                                          ?.copyWith(
                                            color: scheme.onSurfaceVariant,
                                          ),
                                    ),
                                  ),
                                  Text(
                                    'RX ${formatBytes(peer.bytesRx)} · TX ${formatBytes(peer.bytesTx)}',
                                    style: context.textTheme.bodySmall
                                        ?.copyWith(fontWeight: FontWeight.w600),
                                  ),
                                ],
                              ),
                            ],
                          ),
                        ),
                      ],
                    ),
                    VpnPeerAccessNotice(peer: peer),
                    VpnPeerAddressNotice(peer: peer),
                    if (peer.needsFirewallHint) ...<Widget>[
                      const SizedBox(height: 10),
                      NestedPanel(
                        tone: SemanticTone.warning,
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 8,
                        ),
                        child: Wrap(
                          spacing: 8,
                          runSpacing: 6,
                          alignment: WrapAlignment.spaceBetween,
                          crossAxisAlignment: WrapCrossAlignment.center,
                          children: <Widget>[
                            const Text(
                              'Túnel conectado, mas não responde a ping',
                            ),
                            if (canWrite)
                              TextButton(
                                onPressed: busy
                                    ? null
                                    : () => openPeerFirewallHints(peer),
                                child: const Text('Ver regras de firewall'),
                              ),
                          ],
                        ),
                      ),
                    ] else if (peer.pingOutsideTunnel) ...<Widget>[
                      const SizedBox(height: 10),
                      const NestedPanel(
                        tone: SemanticTone.info,
                        padding: EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 8,
                        ),
                        child: Text(
                          'O ping não sai pelo túnel — registre o vpn-probe.',
                        ),
                      ),
                    ],
                    const SizedBox(height: 10),
                    SymmetricalActionBar(
                      spacing: 8,
                      runSpacing: 8,
                      primaryFullWidthWhenOdd: true,
                      children: <Widget>[
                        // A configuração traz a chave privada, uma vez só:
                        // quem apenas consulta não pode gastá-la nem levá-la.
                        if (canWrite)
                          FilledButton.tonalIcon(
                            style: FilledButton.styleFrom(
                              padding: const EdgeInsets.symmetric(
                                horizontal: 10,
                                vertical: 10,
                              ),
                            ),
                            onPressed: busy ? null : () => openPeerConfig(peer),
                            icon: Icon(
                              supportsQr
                                  ? Icons.qr_code_2
                                  : Icons.description_outlined,
                              size: 17,
                            ),
                            label: Text(
                              supportsQr ? 'QR / Config' : 'Config',
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                            ),
                          ),
                        if (peer.pingMonitorId != null)
                          OutlinedButton.icon(
                            style: OutlinedButton.styleFrom(
                              padding: const EdgeInsets.symmetric(
                                horizontal: 10,
                                vertical: 10,
                              ),
                            ),
                            onPressed: () =>
                                context.go('/monitors/${peer.pingMonitorId}'),
                            icon: const Icon(
                              Icons.monitor_heart_outlined,
                              size: 17,
                            ),
                            label: const Text(
                              'Histórico ping',
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                            ),
                          ),
                        if (canWrite) ...<Widget>[
                          OutlinedButton.icon(
                            style: OutlinedButton.styleFrom(
                              padding: const EdgeInsets.symmetric(
                                horizontal: 10,
                                vertical: 10,
                              ),
                            ),
                            onPressed: busy ? null : () => _renamePeer(peer),
                            icon: const Icon(Icons.edit_outlined, size: 17),
                            label: const Text(
                              'Renomear',
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                            ),
                          ),
                          OutlinedButton.icon(
                            style: OutlinedButton.styleFrom(
                              padding: const EdgeInsets.symmetric(
                                horizontal: 10,
                                vertical: 10,
                              ),
                            ),
                            onPressed: busy ? null : () => rotatePeerKeys(peer),
                            icon: const Icon(Icons.key_outlined, size: 17),
                            label: const Text(
                              'Rotacionar',
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                            ),
                          ),
                          OutlinedButton.icon(
                            style: OutlinedButton.styleFrom(
                              padding: const EdgeInsets.symmetric(
                                horizontal: 10,
                                vertical: 10,
                              ),
                            ),
                            onPressed: busy
                                ? null
                                : () => togglePeerAccess(peer),
                            icon: Icon(
                              peer.isActive
                                  ? Icons.pause_circle_outline
                                  : Icons.play_circle_outline,
                              size: 17,
                            ),
                            label: Text(
                              peer.isActive ? 'Desativar' : 'Reativar',
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                            ),
                          ),
                          if (peer.access != VpnPeerAccess.expired)
                            OutlinedButton.icon(
                              style: OutlinedButton.styleFrom(
                                padding: const EdgeInsets.symmetric(
                                  horizontal: 10,
                                  vertical: 10,
                                ),
                              ),
                              onPressed: busy
                                  ? null
                                  : () => editPeerExpiry(peer),
                              icon: const Icon(Icons.event_outlined, size: 17),
                              label: const Text(
                                'Validade',
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                              ),
                            ),
                          OutlinedButton.icon(
                            style: OutlinedButton.styleFrom(
                              padding: const EdgeInsets.symmetric(
                                horizontal: 10,
                                vertical: 10,
                              ),
                            ),
                            onPressed: busy
                                ? null
                                : () => revokePeerAccess(peer),
                            icon: Icon(
                              Icons.delete_outline,
                              size: 17,
                              color: scheme.error,
                            ),
                            label: Text(
                              'Revogar',
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(color: scheme.error),
                            ),
                          ),
                        ],
                      ],
                    ),
                  ],
                ),
              );
            },
          ),
      ],
    );
  }
}

class _RenamePeerDialog extends StatefulWidget {
  const _RenamePeerDialog({required this.initialName});

  final String initialName;

  @override
  State<_RenamePeerDialog> createState() => _RenamePeerDialogState();
}

class _RenamePeerDialogState extends State<_RenamePeerDialog> {
  late final TextEditingController _ctrl;

  @override
  void initState() {
    super.initState();
    _ctrl = TextEditingController(text: widget.initialName);
  }

  @override
  void dispose() {
    _ctrl.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('Renomear dispositivo VPN'),
      content: TextField(
        controller: _ctrl,
        autofocus: true,
        decoration: const InputDecoration(labelText: 'Nome'),
      ),
      actions: <Widget>[
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Cancelar'),
        ),
        FilledButton(
          onPressed: () => Navigator.of(context).pop(_ctrl.text.trim()),
          child: const Text('Salvar'),
        ),
      ],
    );
  }
}
