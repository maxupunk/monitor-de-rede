import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/clipboard_utils.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Painel com o snippet OIDC do GitHub Actions para `/api/deploy-hooks/github/images` (§2.7).
class ImageUpdateWorkflowSnippet extends StatelessWidget {
  const ImageUpdateWorkflowSnippet({
    super.key,
    required this.snippet,
    this.loading = false,
    this.title = 'Snippet do workflow (GitHub Actions · OIDC)',
  });

  final String snippet;
  final bool loading;
  final String title;

  @override
  Widget build(BuildContext context) {
    if (loading && snippet.trim().isEmpty) {
      return const NestedPanel(
        child: Row(
          children: <Widget>[
            SizedBox(
              width: 16,
              height: 16,
              child: CircularProgressIndicator(strokeWidth: 2),
            ),
            SizedBox(width: 10),
            Expanded(child: Text('Gerando snippet do workflow...')),
          ],
        ),
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        CodeViewer(title: title, code: snippet, maxHeight: 240),
        const SizedBox(height: 6),
        Wrap(
          alignment: WrapAlignment.spaceBetween,
          crossAxisAlignment: WrapCrossAlignment.center,
          spacing: 8,
          runSpacing: 6,
          children: <Widget>[
            Text(
              'Usa OIDC do GitHub (sem segredo estático na URL). '
              'Configure NETMONITOR_URL como variável do repositório.',
              style: context.textTheme.bodySmall?.copyWith(
                color: context.colorScheme.onSurfaceVariant,
              ),
            ),
            TextButton.icon(
              onPressed: () => copyToClipboardWithFeedback(
                context,
                snippet,
                message: 'Snippet do workflow copiado.',
              ),
              icon: const Icon(Icons.copy, size: 15),
              label: const Text('Copiar workflow'),
              style: TextButton.styleFrom(
                visualDensity: VisualDensity.compact,
                tapTargetSize: MaterialTapTargetSize.shrinkWrap,
              ),
            ),
          ],
        ),
      ],
    );
  }
}
