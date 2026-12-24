import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/features/servers/models/registry_models.dart';
import 'package:netmonitor_app/features/servers/providers/registry_provider.dart';
import 'package:netmonitor_app/features/servers/widgets/registry/registry_named_containers.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Os nomes antigos que ainda servem para baixar, depois de trocar o
/// identificador de uma aplicação. Some quando não há nenhum.
class RegistryAliasesCard extends ConsumerStatefulWidget {
  const RegistryAliasesCard({
    super.key,
    required this.aliases,
    required this.canAdmin,
  });

  final List<RegistryNamespaceAlias> aliases;
  final bool canAdmin;

  @override
  ConsumerState<RegistryAliasesCard> createState() =>
      _RegistryAliasesCardState();
}

class _RegistryAliasesCardState extends ConsumerState<RegistryAliasesCard> {
  int? _releasing;

  Future<void> _release(RegistryNamespaceAlias alias) async {
    setState(() => _releasing = alias.id);
    final List<RegistryAliasToken> tokens;
    try {
      tokens = await ref.read(registryProvider.notifier).aliasTokens(alias.id);
    } catch (err) {
      if (!mounted) return;
      setState(() => _releasing = null);
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            describeActionError(
              err,
              fallback: 'Não foi possível conferir os tokens.',
            ),
          ),
        ),
      );
      return;
    }
    if (!mounted) return;
    setState(() => _releasing = null);
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Liberar o nome "${alias.namespace}"?',
      message:
          'Baixar imagens por "${alias.namespace}/" deixa de funcionar, e '
          'outra aplicação pode usar o nome. Antes, troque para '
          '"${alias.target}/" nos arquivos compose que ainda citam o nome '
          'antigo. As imagens não são apagadas.',
      details: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          RegistryNamedContainers(
            namespace: alias.namespace,
            containers: alias.containers,
            known: alias.containersKnown,
          ),
          const SizedBox(height: 12),
          _MovedTokens(tokens: tokens),
        ],
      ),
      confirmLabel: 'Liberar nome',
    );
    if (!confirmed || !mounted) return;
    setState(() => _releasing = alias.id);
    final messenger = ScaffoldMessenger.of(context);
    try {
      await ref.read(registryProvider.notifier).releaseAlias(alias.id);
      messenger.showSnackBar(
        SnackBar(content: Text('Nome "${alias.namespace}" liberado.')),
      );
    } catch (err) {
      messenger.showSnackBar(
        SnackBar(
          content: Text(
            describeActionError(
              err,
              fallback: 'Não foi possível liberar o nome.',
            ),
          ),
        ),
      );
    } finally {
      if (mounted) setState(() => _releasing = null);
    }
  }

  @override
  Widget build(BuildContext context) {
    return SectionCard(
      title: 'Nomes antigos',
      subtitle:
          'Continuam servindo para baixar. Para enviar, só o nome novo vale.',
      icon: Icons.drive_file_rename_outline,
      iconTone: SemanticTone.info,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          for (final alias in widget.aliases)
            Padding(
              padding: const EdgeInsets.only(bottom: 8),
              child: NestedPanel(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: <Widget>[
                    Text(
                      '${alias.namespace}/ → ${alias.target}/',
                      style: context.textTheme.bodyMedium?.copyWith(
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    const SizedBox(height: 4),
                    RegistryNamedContainers(
                      namespace: alias.namespace,
                      containers: alias.containers,
                      known: alias.containersKnown,
                    ),
                    if (widget.canAdmin)
                      Align(
                        alignment: Alignment.centerRight,
                        child: TextButton.icon(
                          onPressed: _releasing == null
                              ? () => _release(alias)
                              : null,
                          icon: const Icon(Icons.link_off, size: 18),
                          label: Text(
                            _releasing == alias.id
                                ? 'Aguarde…'
                                : 'Liberar nome',
                          ),
                        ),
                      ),
                  ],
                ),
              ),
            ),
        ],
      ),
    );
  }
}

/// Os tokens que passam a citar o nome atual quando o antigo é liberado.
class _MovedTokens extends StatelessWidget {
  const _MovedTokens({required this.tokens});

  final List<RegistryAliasToken> tokens;

  @override
  Widget build(BuildContext context) {
    final style = context.textTheme.bodySmall?.copyWith(
      color: context.colorScheme.onSurface,
    );
    if (tokens.isEmpty) {
      return Text('Nenhum token de acesso cita o nome antigo.', style: style);
    }
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Text(
          'Estes tokens passam a citar o nome atual, sem precisar trocar a '
          'senha no Docker:',
          style: style?.copyWith(fontWeight: FontWeight.w700),
        ),
        for (final token in tokens)
          Text(
            '• ${token.name} (${token.owner}): ${token.from.join(', ')} → '
            '${token.to.join(', ')}',
            style: style,
          ),
      ],
    );
  }
}
