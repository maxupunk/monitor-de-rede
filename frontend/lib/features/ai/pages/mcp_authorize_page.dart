import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/external_link.dart';
import 'package:netmonitor_app/features/ai/models/mcp_models.dart';
import 'package:netmonitor_app/features/ai/providers/mcp_provider.dart';
import 'package:netmonitor_app/features/ai/widgets/mcp_grant_form.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// `/mcp/authorize`: a pessoa decide o que um agente externo (Meta Muse no
/// WhatsApp) pode fazer no NetMonitor. Quem abre esta tela é o agente.
class McpAuthorizePage extends ConsumerStatefulWidget {
  const McpAuthorizePage({super.key, required this.query});

  /// Os parâmetros do OAuth, como o agente os montou.
  final Map<String, String> query;

  @override
  ConsumerState<McpAuthorizePage> createState() => _McpAuthorizePageState();
}

class _McpAuthorizePageState extends ConsumerState<McpAuthorizePage> {
  McpConnectionRequest? _request;
  String? _error;
  bool _granted = false;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) => _load());
  }

  Future<void> _load() async {
    if (!mounted) return;
    setState(() => _error = null);
    final notifier = ref.read(mcpProvider.notifier);
    try {
      final request = await notifier.fetchConnectionRequest(widget.query);
      await notifier.loadAll();
      if (mounted) setState(() => _request = request);
    } catch (err) {
      if (!mounted) return;
      setState(
        () => _error = describeError(
          err,
          fallback: 'Não foi possível ler o pedido de conexão.',
        ),
      );
    }
  }

  Future<void> _approve(McpTokenGrant grant) async {
    final url = await ref
        .read(mcpProvider.notifier)
        .approveConnection(query: widget.query, grant: grant);
    if (mounted) setState(() => _granted = true);
    await continueAtUrl(url);
  }

  @override
  Widget build(BuildContext context) {
    final request = _request;
    final state = ref.watch(mcpProvider);
    final overview = state.overview;
    final error = _error ?? (request != null ? state.error : null);

    return Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.all(16),
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 640),
          child: _granted
              ? const SectionCard(
                  title: 'Acesso liberado',
                  icon: Icons.check_circle_outline,
                  iconTone: SemanticTone.success,
                  child: Text(
                    'Voltando ao agente para concluir. Você pode fechar esta '
                    'tela. Para cancelar o acesso depois, revogue-o em '
                    'Configurações → Inteligência artificial → Servidor MCP.',
                  ),
                )
              : error != null
              ? ErrorStateView(
                  title: 'Conexão não concluída',
                  message: error,
                  onRetry: _load,
                )
              : request == null || overview == null
              ? const LoadingStateView(message: 'Lendo o pedido de conexão...')
              : SectionCard(
                  title: '${request.clientName} quer acessar o NetMonitor',
                  subtitle: 'Escolha o que ele pode ver e fazer em seu nome.',
                  icon: Icons.smart_toy_outlined,
                  iconTone: SemanticTone.ai,
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: <Widget>[
                      NestedPanel(
                        tone: SemanticTone.warning,
                        child: Text(
                          'O acesso será entregue a ${request.redirectHost}. '
                          'Só continue se foi você quem pediu esta conexão e '
                          'reconhece este endereço.',
                        ),
                      ),
                      const SizedBox(height: 16),
                      McpGrantForm(
                        overview: overview,
                        initialName: request.clientName,
                        nameLabel: 'Nome desta conexão',
                        submitLabel: 'Liberar acesso',
                        submitIcon: Icons.check,
                        onSubmit: _approve,
                        secondaryAction: OutlinedButton(
                          onPressed: () => continueAtUrl(request.denyUrl),
                          child: const Text('Recusar'),
                        ),
                      ),
                    ],
                  ),
                ),
        ),
      ),
    );
  }
}
