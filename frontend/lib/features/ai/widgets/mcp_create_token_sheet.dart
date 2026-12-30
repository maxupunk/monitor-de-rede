import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/features/ai/models/mcp_models.dart';
import 'package:netmonitor_app/features/ai/providers/mcp_provider.dart';
import 'package:netmonitor_app/features/ai/widgets/mcp_grant_form.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';

/// Abre o formulário adaptativo para criar um token pessoal MCP com escopos granulares.
Future<McpTokenCreated?> showCreateMcpTokenSheet(
  BuildContext context, {
  required McpOverview overview,
  String initialName = '',
  McpGrantPreset initialPreset = McpGrantPreset.readOnly,
}) {
  return showAdaptiveFormSheet<McpTokenCreated>(
    context: context,
    title: 'Novo token MCP',
    subtitle: 'Conceda apenas os escopos necessários para o agente externo.',
    maxWidth: 620,
    builder: (_) => Consumer(
      builder: (context, ref, _) => McpGrantForm(
        overview: overview,
        initialName: initialName,
        initialPreset: initialPreset,
        submitLabel: 'Criar token',
        onSubmit: (grant) async {
          final created = await ref
              .read(mcpProvider.notifier)
              .createToken(
                name: grant.name,
                scopes: grant.scopes,
                allowedApplicationIds: grant.allowedApplicationIds,
                ttlDays: grant.ttlDays,
              );
          if (context.mounted) Navigator.of(context).pop(created);
        },
      ),
    ),
  );
}
