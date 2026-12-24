import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/vpn/models/vpn_models.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// O agente do dispositivo fala com a central pelo túnel: sem ele, some junto.
String? vpnAgentAccessWarning(VpnPeer peer) {
  final agent = peer.agentName;
  if (agent == null) return null;
  return 'O agente "$agent" usa este túnel para falar com a central: sem o '
      'acesso, o servidor aparece offline e fica sem deploy, Docker e backup '
      'até o acesso voltar.';
}

/// A situação do peer: desativado e vencido não mostram o estado do túnel,
/// que diria "desconectado" para algo desligado de propósito.
class VpnPeerStatusChips extends StatelessWidget {
  const VpnPeerStatusChips({super.key, required this.peer});

  final VpnPeer peer;

  /// Perto do fim, o prazo passa a chamar atenção.
  static const Duration _soon = Duration(days: 1);

  @override
  Widget build(BuildContext context) {
    final expiresAt = parseDateOrNull(peer.expiresAt);
    return Wrap(
      spacing: 6,
      runSpacing: 4,
      children: switch (peer.access) {
        VpnPeerAccess.disabled => const <Widget>[
          SemanticChip(
            label: 'Desativado',
            tone: SemanticTone.warning,
            icon: Icons.pause_circle_outline,
            compact: true,
          ),
        ],
        VpnPeerAccess.expired => const <Widget>[
          SemanticChip(
            label: 'Vencido',
            tone: SemanticTone.error,
            icon: Icons.event_busy_outlined,
            compact: true,
          ),
        ],
        VpnPeerAccess.active => <Widget>[
          SemanticChip(
            label: peer.connectionStatus.label,
            tone: peer.connectionStatus.tone,
            icon: peer.connectionStatus.icon,
            compact: true,
          ),
          if (expiresAt != null)
            Tooltip(
              message: 'Acesso válido até ${formatDateTime(expiresAt)}',
              child: SemanticChip(
                label: 'Vence ${formatTimeUntil(expiresAt)}',
                tone: expiresAt.difference(DateTime.now()) <= _soon
                    ? SemanticTone.warning
                    : SemanticTone.info,
                icon: Icons.event_outlined,
                compact: true,
              ),
            ),
        ],
      },
    );
  }
}

/// Por que o peer está fora da VPN e o que fica guardado. Vazio com o acesso
/// valendo.
class VpnPeerAccessNotice extends StatelessWidget {
  const VpnPeerAccessNotice({super.key, required this.peer});

  final VpnPeer peer;

  @override
  Widget build(BuildContext context) {
    if (peer.isActive) return const SizedBox.shrink();
    final expired = peer.access == VpnPeerAccess.expired;
    final tone = expired ? SemanticTone.error : SemanticTone.warning;
    final since = expired ? peer.expiresAt : peer.suspendedAt;
    final when = since == null ? '' : ' em ${formatDateTime(since)}';
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 10),
      child: NestedPanel(
        tone: tone,
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
        child: Text(
          '${expired ? 'A validade venceu' : 'Acesso desativado'}$when. Os '
          'monitores que usam o túnel estão pausados. Ao reativar, volta com o '
          'mesmo IP e a mesma configuração.',
          style: context.textTheme.bodySmall?.copyWith(
            fontWeight: FontWeight.w600,
            color: context.semanticColors
                .resolve(tone, context.colorScheme)
                .onContainer,
          ),
        ),
      ),
    );
  }
}

/// Escolhe até quando o acesso vale. Devolve `null` ao cancelar.
Future<VpnPeerExpiry?> showVpnPeerExpiryDialog({
  required BuildContext context,
  required VpnPeer peer,
  required String title,
  required String confirmLabel,
}) => showDialog<VpnPeerExpiry>(
  context: context,
  builder: (_) =>
      _ExpiryDialog(peer: peer, title: title, confirmLabel: confirmLabel),
);

class _ExpiryDialog extends StatefulWidget {
  const _ExpiryDialog({
    required this.peer,
    required this.title,
    required this.confirmLabel,
  });

  final VpnPeer peer;
  final String title;
  final String confirmLabel;

  @override
  State<_ExpiryDialog> createState() => _ExpiryDialogState();
}

class _ExpiryDialogState extends State<_ExpiryDialog> {
  static const List<(String, Duration)> _presets = <(String, Duration)>[
    ('1 dia', Duration(days: 1)),
    ('7 dias', Duration(days: 7)),
    ('30 dias', Duration(days: 30)),
  ];

  /// O prazo já vencido não serve de ponto de partida: abre em "Sem prazo".
  late DateTime? _expiresAt = _currentExpiry();
  int? _preset;
  String? _error;

  DateTime? _currentExpiry() {
    final current = parseDateOrNull(widget.peer.expiresAt);
    return current != null && current.isAfter(DateTime.now()) ? current : null;
  }

  void _choose(DateTime? value, {int? preset}) => setState(() {
    _expiresAt = value;
    _preset = preset;
    _error = null;
  });

  Future<void> _pick() async {
    final now = DateTime.now();
    final initial = _expiresAt ?? now.add(const Duration(days: 1));
    final date = await showDatePicker(
      context: context,
      initialDate: initial,
      firstDate: DateTime(now.year, now.month, now.day),
      lastDate: DateTime(initial.year + 10),
      helpText: 'Último dia de acesso',
    );
    if (date == null || !mounted) return;
    final time = await showTimePicker(
      context: context,
      initialTime: TimeOfDay.fromDateTime(initial),
      helpText: 'Horário em que o acesso termina',
    );
    if (time == null || !mounted) return;
    _choose(DateTime(date.year, date.month, date.day, time.hour, time.minute));
  }

  void _confirm() {
    final value = _expiresAt;
    if (value != null && !value.isAfter(DateTime.now())) {
      setState(() => _error = 'Escolha uma data e hora no futuro.');
      return;
    }
    Navigator.of(context).pop(VpnPeerExpiry(value));
  }

  @override
  Widget build(BuildContext context) {
    final value = _expiresAt;
    final warning = vpnAgentAccessWarning(widget.peer);
    return AlertDialog(
      scrollable: true,
      title: Text(widget.title),
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          const Text(
            'No fim do prazo o dispositivo sai da VPN sozinho. O IP, as chaves '
            'e o histórico continuam guardados.',
          ),
          const SizedBox(height: 12),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: <Widget>[
              ChoiceChip(
                label: const Text('Sem prazo'),
                selected: value == null,
                onSelected: (_) => _choose(null),
              ),
              for (final (index, (label, duration)) in _presets.indexed)
                ChoiceChip(
                  label: Text(label),
                  selected: _preset == index,
                  onSelected: (_) =>
                      _choose(DateTime.now().add(duration), preset: index),
                ),
              ActionChip(
                avatar: const Icon(Icons.edit_calendar_outlined, size: 18),
                label: const Text('Escolher data'),
                onPressed: _pick,
              ),
            ],
          ),
          const SizedBox(height: 12),
          Text(
            value == null
                ? 'O acesso vale até você desativar.'
                : 'O acesso termina em ${formatDateTime(value)}.',
            style: context.textTheme.bodyMedium?.copyWith(
              fontWeight: FontWeight.w600,
            ),
          ),
          if (_error != null) ...<Widget>[
            const SizedBox(height: 8),
            Text(
              _error!,
              style: TextStyle(
                color: context.colorScheme.error,
                fontWeight: FontWeight.w600,
              ),
            ),
          ],
          if (value != null && warning != null) ...<Widget>[
            const SizedBox(height: 12),
            NestedPanel(tone: SemanticTone.warning, child: Text(warning)),
          ],
        ],
      ),
      actions: <Widget>[
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Cancelar'),
        ),
        FilledButton(onPressed: _confirm, child: Text(widget.confirmLabel)),
      ],
    );
  }
}
