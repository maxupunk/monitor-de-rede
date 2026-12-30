import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/features/ai/models/mcp_models.dart';
import 'package:netmonitor_app/features/ai/providers/mcp_provider.dart';
import 'package:netmonitor_app/features/ai/widgets/mcp_create_token_sheet.dart';
import 'package:netmonitor_app/features/ai/widgets/mcp_endpoint_picker.dart';
import 'package:netmonitor_app/features/ai/widgets/mcp_grant_form.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// O endereço que o Muse alcança: ele chama da nuvem da Meta, então só serve
/// um público e com HTTPS.
McpEndpointOption? pickMuseEndpoint(List<McpEndpointOption> options) =>
    options.where((option) => !option.internal && option.https).firstOrNull;

/// O pedido pronto para quando o Muse não mostra o campo de endereço.
String buildMuseConnectorPrompt(String endpointUrl) =>
    'Crie um conector personalizado para o meu servidor MCP "NetMonitor" em '
    '$endpointUrl (Streamable HTTP, com login OAuth). Quando a página de '
    'autorização abrir, eu libero o acesso.';

/// Passo a passo para controlar o NetMonitor pelo WhatsApp com o Meta Muse.
Future<void> showMcpWhatsAppSheet(
  BuildContext context, {
  required List<McpEndpointOption> endpointOptions,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Usar pelo WhatsApp (Meta Muse)',
    subtitle: 'Converse com o Muse e ele consulta e opera o NetMonitor.',
    maxWidth: 640,
    builder: (_) =>
        _McpWhatsAppGuide(endpoint: pickMuseEndpoint(endpointOptions)),
  );
}

class _McpWhatsAppGuide extends ConsumerWidget {
  const _McpWhatsAppGuide({required this.endpoint});

  final McpEndpointOption? endpoint;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final state = ref.watch(mcpProvider);
    final overview = state.overview ?? const McpOverview();
    final settings = overview.settings;
    final open = settings.enabled && settings.allowPublicOrigin;
    final url = endpoint?.endpointUrl;
    final ready = url != null && open;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        _Step(
          number: 1,
          title: 'Endereço público com HTTPS',
          done: url != null,
          child: Text(
            url ??
                'O Muse chama a central pela internet, e nenhum endereço '
                    'público com HTTPS foi encontrado. Publique o NetMonitor '
                    'num domínio (Cloudflare Tunnel ou proxy reverso) e '
                    'cadastre-o em Configurações → Conectividade, '
                    'ou abra esta tela pelo domínio.',
          ),
        ),
        _Step(
          number: 2,
          title: 'Conexões externas liberadas',
          done: open,
          child: open
              ? const Text(
                  'O MCP aceita chamadas de fora, sempre com um acesso que '
                  'você autorizou.',
                )
              : Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Text(
                      overview.canManageSettings
                          ? 'O MCP só aceita a rede interna e a VPN. Para o '
                                'Muse chegar até ele, libere conexões externas: '
                                'quem não tiver um acesso autorizado continua '
                                'recusado.'
                          : 'O MCP só aceita a rede interna e a VPN. Peça a um '
                                'administrador para liberar conexões externas.',
                    ),
                    if (overview.canManageSettings) ...<Widget>[
                      const SizedBox(height: 8),
                      FilledButton.tonalIcon(
                        onPressed: state.savingSettings
                            ? null
                            : () => ref
                                  .read(mcpProvider.notifier)
                                  .updateSettings(
                                    enabled: true,
                                    allowPublicOrigin: true,
                                  ),
                        icon: const Icon(Icons.public, size: 18),
                        label: const Text('Liberar conexões externas'),
                      ),
                    ],
                    if (state.error != null) ...<Widget>[
                      const SizedBox(height: 8),
                      NestedPanel(
                        tone: SemanticTone.error,
                        child: Text(state.error!),
                      ),
                    ],
                  ],
                ),
        ),
        _Step(
          number: 3,
          title: 'Adicione o conector no Muse',
          child: ready
              ? Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: <Widget>[
                    const Text(
                      'No app do Muse, abra Configurações → Conectores → '
                      'Adicionar conector personalizado e cole o endereço:',
                    ),
                    const SizedBox(height: 8),
                    CodeViewer(title: 'Endereço', code: url),
                    const SizedBox(height: 10),
                    const Text(
                      'Se essa opção não aparecer, envie esta mensagem ao Muse:',
                    ),
                    const SizedBox(height: 8),
                    CodeViewer(
                      title: 'Mensagem',
                      code: buildMuseConnectorPrompt(url),
                    ),
                  ],
                )
              : const Text('Conclua os passos acima para ver o endereço.'),
        ),
        const _Step(
          number: 4,
          title: 'Libere o acesso aqui no NetMonitor',
          child: Text(
            'O Muse abre uma página desta central. Entre com a sua conta, '
            'confira o que ele poderá fazer e toque em "Liberar acesso".',
          ),
        ),
        const _Step(
          number: 5,
          title: 'Converse pelo WhatsApp',
          child: Text(
            'Peça na conversa com o Muse, por exemplo: "Quais alertas estão '
            'abertos no NetMonitor?" ou "Silencie o alerta do roteador da '
            'filial por 1 hora".',
          ),
        ),
        if (ready) ...<Widget>[
          NestedPanel(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                const Text(
                  'O Muse pediu uma chave de API em vez de abrir a página? '
                  'Crie um token e cole-o onde ele pedir.',
                ),
                const SizedBox(height: 8),
                OutlinedButton.icon(
                  onPressed: () async {
                    final created = await showCreateMcpTokenSheet(
                      context,
                      overview: overview,
                      initialName: 'Meta Muse',
                      initialPreset: McpGrantPreset.control,
                    );
                    // O token aparece no cartão, atrás deste guia.
                    if (created != null && context.mounted) {
                      Navigator.of(context).pop();
                    }
                  },
                  icon: const Icon(Icons.vpn_key_outlined, size: 18),
                  label: const Text('Criar token para o Muse'),
                ),
              ],
            ),
          ),
          const SizedBox(height: 12),
        ],
        const NestedPanel(
          tone: SemanticTone.info,
          child: Text(
            'O Muse é um serviço da Meta e está sendo liberado por país e por '
            'conta. O que ele consultar aqui passa pela Meta. Para cortar o '
            'acesso, revogue o token na lista deste cartão.',
          ),
        ),
      ],
    );
  }
}

class _Step extends StatelessWidget {
  const _Step({
    required this.number,
    required this.title,
    required this.child,
    this.done,
  });

  final int number;
  final String title;
  final Widget child;

  /// `null`: a central não tem como saber.
  final bool? done;

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.only(bottom: 16),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Wrap(
            spacing: 8,
            runSpacing: 4,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: <Widget>[
              Text(
                '$number. $title',
                style: context.textTheme.titleSmall?.copyWith(
                  fontWeight: FontWeight.w700,
                ),
              ),
              if (done case final bool ok)
                SemanticChip(
                  label: ok ? 'Pronto' : 'Pendente',
                  tone: ok ? SemanticTone.success : SemanticTone.warning,
                  compact: true,
                ),
            ],
          ),
          const SizedBox(height: 6),
          child,
        ],
      ),
    );
  }
}
