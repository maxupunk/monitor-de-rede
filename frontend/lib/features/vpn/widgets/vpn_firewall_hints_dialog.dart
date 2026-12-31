import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/clipboard_utils.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';

/// Modal que exibe as regras de firewall sugeridas quando o túnel responde mas o ping não passa.
/// Quando [onOpenFirewallWizard] é fornecido, promove o atalho direto para o assistente do Firewall
/// (mantendo desacoplamento ADR 017: `vpn` não importa `firewall`).
Future<void> showVpnFirewallHintsDialog({
  required BuildContext context,
  required String deviceName,
  required String rulesContent,
  VoidCallback? onOpenFirewallWizard,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Regras de firewall · $deviceName',
    subtitle:
        'O túnel está conectado, mas o equipamento bloqueia ICMP vindo da VPN.',
    maxWidth: 640,
    actions: <Widget>[
      TextButton(
        onPressed: () => Navigator.of(context).pop(),
        child: const Text('Fechar'),
      ),
      OutlinedButton.icon(
        onPressed: () => copyToClipboardWithFeedback(
          context,
          rulesContent,
          message: 'Regras copiadas para a área de transferência.',
        ),
        icon: const Icon(Icons.copy, size: 18),
        label: const Text('Copiar regras'),
      ),
      if (onOpenFirewallWizard != null)
        FilledButton.icon(
          onPressed: () {
            Navigator.of(context).pop();
            onOpenFirewallWizard();
          },
          icon: const Icon(Icons.shield_outlined, size: 18),
          label: const Text('Abrir assistente no Firewall'),
        ),
    ],
    builder: (_) => CodeViewer(
      title: 'Comandos sugeridos',
      code: rulesContent,
      maxHeight: 340,
    ),
  );
}
