import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/servers/utils/image_update_presentation.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Diálogo único de confirmação de lote de atualização de imagens (§7).
Future<bool> showImageUpdateBatchDialog(
  BuildContext context, {
  required String title,
  required ImageUpdateBatchPreview preview,
}) async {
  final result = await showAdaptiveFormSheet<bool>(
    context: context,
    title: title,
    subtitle: 'Confira a ordem de execução antes de atualizar os containers',
    maxWidth: 600,
    builder: (sheetCtx) => ImageUpdateBatchDialogBody(
      preview: preview,
      onCancel: () => Navigator.of(sheetCtx).pop(false),
      onConfirm: () => Navigator.of(sheetCtx).pop(true),
    ),
  );
  return result == true;
}

/// Corpo do diálogo de lote (exposto para testes de widget).
class ImageUpdateBatchDialogBody extends StatelessWidget {
  const ImageUpdateBatchDialogBody({
    super.key,
    required this.preview,
    required this.onCancel,
    required this.onConfirm,
  });

  final ImageUpdateBatchPreview preview;
  final VoidCallback onCancel;
  final VoidCallback onConfirm;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    final warningColors = context.semanticColors.resolve(
      SemanticTone.warning,
      scheme,
    );

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        NestedPanel(
          tone: SemanticTone.warning,
          padding: const EdgeInsets.all(12),
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Icon(
                Icons.warning_amber_outlined,
                size: 18,
                color: warningColors.foreground,
              ),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  'Cada container fica fora do ar alguns segundos; se o novo não '
                  'ficar saudável em 90 s, volta sozinho; o lote para na primeira falha.',
                  style: context.textTheme.bodySmall?.copyWith(
                    color: warningColors.onContainer,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
            ],
          ),
        ),
        const SizedBox(height: 14),
        Text(
          'Ordem de execução (${preview.included.length})',
          style: context.textTheme.titleSmall?.copyWith(
            fontWeight: FontWeight.w700,
          ),
        ),
        const SizedBox(height: 8),
        if (preview.included.isEmpty)
          const NestedPanel(
            tone: SemanticTone.info,
            child: Text(
              'Nenhum container elegível para atualização neste lote.',
            ),
          )
        else
          for (final (idx, item) in preview.included.indexed) ...<Widget>[
            NestedPanel(
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
              child: Row(
                children: <Widget>[
                  SemanticChip(
                    label: '${idx + 1}',
                    tone: SemanticTone.primary,
                    compact: true,
                  ),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: <Widget>[
                        Text(
                          item.name,
                          style: context.textTheme.bodyMedium?.copyWith(
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                        Text(
                          '${item.image} · ${shortImageDigest(item.localDigest)} → ${shortImageDigest(item.remoteDigest)}',
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: context.textTheme.bodySmall?.copyWith(
                            fontFamily: 'monospace',
                            color: scheme.onSurfaceVariant,
                          ),
                        ),
                      ],
                    ),
                  ),
                ],
              ),
            ),
            const SizedBox(height: 6),
          ],
        if (preview.excluded.isNotEmpty) ...<Widget>[
          const SizedBox(height: 10),
          Text(
            'Ficam de fora (${preview.excluded.length})',
            style: context.textTheme.titleSmall?.copyWith(
              fontWeight: FontWeight.w700,
              color: scheme.onSurfaceVariant,
            ),
          ),
          const SizedBox(height: 6),
          for (final entry in preview.excluded) ...<Widget>[
            NestedPanel(
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Text(
                    entry.container.name,
                    style: context.textTheme.bodySmall?.copyWith(
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                  const SizedBox(height: 2),
                  Text(
                    entry.reason,
                    style: context.textTheme.bodySmall?.copyWith(
                      color: scheme.onSurfaceVariant,
                    ),
                  ),
                ],
              ),
            ),
            const SizedBox(height: 6),
          ],
        ],
        const SizedBox(height: 16),
        Wrap(
          alignment: WrapAlignment.end,
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            OutlinedButton(onPressed: onCancel, child: const Text('Cancelar')),
            FilledButton.icon(
              onPressed: preview.included.isEmpty ? null : onConfirm,
              icon: const Icon(Icons.system_update_alt, size: 18),
              label: Text(
                preview.included.length == 1
                    ? 'Atualizar 1 container'
                    : 'Atualizar ${preview.included.length} containers',
              ),
            ),
          ],
        ),
      ],
    );
  }
}
