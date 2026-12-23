import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/shared/widgets/nested_panel.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Falha de uma parte da tela, com "Tentar novamente", sem esconder o resto.
class InlineErrorPanel extends StatelessWidget {
  const InlineErrorPanel({
    super.key,
    required this.message,
    required this.onRetry,
  });

  final String message;
  final VoidCallback onRetry;

  @override
  Widget build(BuildContext context) {
    return NestedPanel(
      tone: SemanticTone.error,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Text(message),
          const SizedBox(height: 8),
          Align(
            alignment: Alignment.centerRight,
            child: OutlinedButton.icon(
              onPressed: onRetry,
              icon: const Icon(Icons.refresh, size: 16),
              label: const Text('Tentar novamente'),
            ),
          ),
        ],
      ),
    );
  }
}
