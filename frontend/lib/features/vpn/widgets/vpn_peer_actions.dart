import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/features/vpn/models/vpn_models.dart';
import 'package:netmonitor_app/features/vpn/providers/vpn_provider.dart';
import 'package:netmonitor_app/features/vpn/widgets/vpn_firewall_hints_dialog.dart';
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
