import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/clipboard_utils.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// A linha `AGENT_ALLOW=...` para o operador copiar e colar no agente.
class AgentAllowLine extends StatelessWidget {
  const AgentAllowLine({super.key, required this.line});

  final String line;

  @override
  Widget build(BuildContext context) {
    return Row(
      children: <Widget>[
        Expanded(
          child: SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            child: SelectableText(
              line,
              style: context.textTheme.bodySmall?.copyWith(
                fontFamily: 'monospace',
                fontWeight: FontWeight.w700,
              ),
            ),
          ),
        ),
        const SizedBox(width: 8),
        TextButton.icon(
          onPressed: () => copyToClipboardWithFeedback(
            context,
            line,
            message: 'Linha AGENT_ALLOW copiada.',
          ),
          icon: const Icon(Icons.copy, size: 15),
          label: const Text('Copiar'),
          style: TextButton.styleFrom(
            visualDensity: VisualDensity.compact,
            tapTargetSize: MaterialTapTargetSize.shrinkWrap,
          ),
        ),
      ],
    );
  }
}
