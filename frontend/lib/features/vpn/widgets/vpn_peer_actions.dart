import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/vpn/models/vpn_models.dart';
import 'package:netmonitor_app/features/vpn/providers/vpn_provider.dart';
import 'package:netmonitor_app/features/vpn/widgets/vpn_firewall_hints_dialog.dart';
import 'package:netmonitor_app/features/vpn/widgets/vpn_peer_access.dart';
import 'package:netmonitor_app/features/vpn/widgets/vpn_script_viewer.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Ações de um peer, iguais na lista da VPN e na aba VPN do dispositivo.
mixin VpnPeerActions<T extends ConsumerStatefulWidget> on ConsumerState<T> {
  /// Peer com uma ação em curso: os botões dele esperam. Um toque duplo em
  /// "Config" consumiria a chave privada na primeira leitura e abriria por
  /// cima a segunda, já sem ela.
  int? busyPeerId;

  /// Mostra a falha da última ação junto de onde o operador está — o topo da
  /// página pode estar longe do cartão tocado.
  void showVpnError() {
    final message = ref.read(vpnProvider).error;
    if (!mounted || message == null) return;
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(SnackBar(content: Text(message)));
  }

  Future<R?> _run<R>(VpnPeer peer, Future<R?> Function() action) async {
    if (busyPeerId != null) return null;
    setState(() => busyPeerId = peer.id);
    try {
      final result = await action();
      if (result == null || result == false) showVpnError();
      return result;
    } finally {
      if (mounted) setState(() => busyPeerId = null);
    }
  }

  Future<void> _showArtifact(VpnPeer peer, VpnArtifact? artifact) async {
    if (artifact == null || !mounted) return;
    await showVpnScriptViewer(
      context: context,
      ref: ref,
      artifact: artifact,
      peerId: peer.id,
      deviceName: peer.displayName,
    );
  }

  Future<void> openPeerConfig(VpnPeer peer) async {
    final notifier = ref.read(vpnProvider.notifier);
    await _showArtifact(
      peer,
      await _run(peer, () => notifier.fetchConfig(peer.id)),
    );
  }

  Future<void> rotatePeerKeys(VpnPeer peer) async {
    final notifier = ref.read(vpnProvider.notifier);
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Rotacionar chaves de ${peer.displayName}?',
      message:
          'A chave atual deixa de valer na hora. O dispositivo só volta a '
          'conectar depois de receber a nova configuração.',
      confirmLabel: 'Rotacionar',
      tone: SemanticTone.warning,
      icon: Icons.key_outlined,
    );
    if (!confirmed || !mounted) return;
    await _showArtifact(
      peer,
      await _run(peer, () => notifier.rotateKeys(peer.id)),
    );
  }

  Future<void> _changeAccess(
    VpnPeer peer,
    String done, {
    bool? enabled,
    VpnPeerExpiry? expiry,
  }) async {
    final notifier = ref.read(vpnProvider.notifier);
    final ok = await _run(
      peer,
      () => notifier.setPeerAccess(peer.id, enabled: enabled, expiry: expiry),
    );
    if (ok != true || !mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(done)));
  }

  /// Tira o dispositivo da VPN sem excluí-lo, ou o devolve.
  Future<void> togglePeerAccess(VpnPeer peer) =>
      peer.isActive ? _disablePeer(peer) : _reactivatePeer(peer);

  Future<void> _disablePeer(VpnPeer peer) async {
    final warning = vpnAgentAccessWarning(peer);
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Desativar ${peer.displayName}?',
      message:
          'O dispositivo sai da VPN na hora, inclusive se for por ele que você '
          'está conectado agora. O IP, as chaves e o histórico ficam '
          'guardados. Os monitores que usam o túnel ficam pausados e não geram '
          'alerta de queda.',
      confirmLabel: 'Desativar',
      tone: SemanticTone.warning,
      icon: Icons.pause_circle_outline,
      details: warning == null
          ? null
          : NestedPanel(tone: SemanticTone.warning, child: Text(warning)),
    );
    if (!confirmed || !mounted) return;
    await _changeAccess(
      peer,
      '${peer.displayName} saiu da VPN.',
      enabled: false,
    );
  }

  Future<void> _reactivatePeer(VpnPeer peer) async {
    final done = '${peer.displayName} pode entrar na VPN de novo.';
    // Com o prazo já passado, reativar pede um novo.
    final expiresAt = parseDateOrNull(peer.expiresAt);
    if (expiresAt != null && !expiresAt.isAfter(DateTime.now())) {
      final expiry = await showVpnPeerExpiryDialog(
        context: context,
        peer: peer,
        title: 'Reativar ${peer.displayName}',
        confirmLabel: 'Reativar',
      );
      if (expiry == null || !mounted) return;
      await _changeAccess(peer, done, enabled: true, expiry: expiry);
      return;
    }
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Reativar ${peer.displayName}?',
      message:
          'O dispositivo volta a entrar na VPN com o mesmo IP e a mesma '
          'configuração. Os monitores pausados voltam a medir quando o túnel '
          'reconectar, em até 3 minutos.',
      confirmLabel: 'Reativar',
      tone: SemanticTone.success,
      icon: Icons.play_circle_outline,
    );
    if (!confirmed || !mounted) return;
    await _changeAccess(peer, done, enabled: true);
  }

  Future<void> editPeerExpiry(VpnPeer peer) async {
    final expiry = await showVpnPeerExpiryDialog(
      context: context,
      peer: peer,
      title: 'Validade de ${peer.displayName}',
      confirmLabel: 'Salvar',
    );
    if (expiry == null || !mounted) return;
    await _changeAccess(peer, 'Validade atualizada.', expiry: expiry);
  }

  Future<bool> revokePeerAccess(VpnPeer peer) async {
    final notifier = ref.read(vpnProvider.notifier);
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Revogar ${peer.displayName}?',
      message:
          'O túnel cai e o IP ${peer.ipAddress} volta a ficar livre. O '
          'dispositivo também sai do inventário, com os monitores e o '
          'histórico dele. Não dá para desfazer.',
      confirmLabel: 'Revogar e excluir',
      tone: SemanticTone.error,
      icon: Icons.delete_outline,
    );
    if (!confirmed || !mounted) return false;
    final ok = await _run(peer, () => notifier.revokePeer(peer.id)) ?? false;
    if (ok && mounted) {
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(const SnackBar(content: Text('Acesso VPN revogado.')));
    }
    return ok;
  }

  Future<void> openPeerFirewallHints(VpnPeer peer) async {
    final notifier = ref.read(vpnProvider.notifier);
    final rules = await _run(peer, () => notifier.fetchFirewallHints(peer.id));
    if (rules == null || !mounted) return;
    await showVpnFirewallHintsDialog(
      context: context,
      deviceName: peer.displayName,
      rulesContent: rules,
      onOpenFirewallWizard: () {
        if (!mounted) return;
        final deviceParam = peer.deviceId > 0
            ? 'deviceId=${peer.deviceId}&'
            : '';
        context.go('/firewall/rules?${deviceParam}wizard=allow-vpn-icmp');
      },
    );
  }
}

/// O IP do cadastro não serve para o túnel: diz onde corrigir. Vazio quando o
/// endereço está certo.
class VpnPeerAddressNotice extends StatelessWidget {
  const VpnPeerAddressNotice({super.key, required this.peer});

  final VpnPeer peer;

  @override
  Widget build(BuildContext context) {
    if (!peer.addressMisplaced) return const SizedBox.shrink();
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 10),
      child: NestedPanel(
        tone: SemanticTone.error,
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
        child: Text(
          peer.ipAddress.isEmpty
              ? 'Dispositivo sem IP no cadastro, fora da VPN: corrija no dispositivo.'
              : 'IP do cadastro fora da faixa da VPN: corrija no dispositivo.',
          style: context.textTheme.bodySmall?.copyWith(
            fontWeight: FontWeight.w600,
            color: context.semanticColors
                .resolve(SemanticTone.error, context.colorScheme)
                .onContainer,
          ),
        ),
      ),
    );
  }
}

/// Por que nenhum dispositivo conecta agora, quando a causa é o servidor: ele
/// foi desativado ou o serviço WireGuard não está de pé. Vazio no caso normal.
class VpnServerHealthNotice extends ConsumerWidget {
  const VpnServerHealthNotice({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final server = ref.watch(vpnProvider).serverState;
    final disabled = server?.isDisabled ?? false;
    if (server == null || (!disabled && server.interfaceUp != false)) {
      return const SizedBox.shrink();
    }
    final tone = disabled ? SemanticTone.warning : SemanticTone.error;
    final style = context.textTheme.bodySmall?.copyWith(
      color: context.semanticColors
          .resolve(tone, context.colorScheme)
          .onContainer,
    );
    return Padding(
      padding: const EdgeInsets.only(bottom: 12),
      child: NestedPanel(
        tone: tone,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Text(
              disabled
                  ? 'Servidor VPN desativado'
                  : 'O serviço WireGuard não está respondendo',
              style: style?.copyWith(fontWeight: FontWeight.w700),
            ),
            const SizedBox(height: 4),
            Text(
              disabled
                  ? 'Nenhum dispositivo conecta. Os cadastros e as chaves '
                        'continuam guardados e voltam a valer ao reativar.'
                  : 'Nenhum dispositivo conecta até ele voltar. Confira se o '
                        'container da central tem a permissão NET_ADMIN e o '
                        'dispositivo /dev/net/tun; o motivo aparece no log '
                        'dele, em "netmonitor-watcher".',
              style: style,
            ),
            if (!disabled)
              TextButton.icon(
                onPressed: () => ref.read(vpnProvider.notifier).fetchServer(),
                icon: const Icon(Icons.refresh, size: 18),
                label: const Text('Verificar de novo'),
              ),
          ],
        ),
      ),
    );
  }
}
