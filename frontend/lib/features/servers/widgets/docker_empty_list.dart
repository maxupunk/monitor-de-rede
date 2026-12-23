import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/features/servers/providers/docker_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';

/// O lugar de uma lista do Docker sem itens, dizendo por quê: os dados ainda
/// não chegaram, o servidor está desconectado ou não há mesmo nada. "Nenhum
/// volume" antes da primeira resposta fazia parecer que tudo tinha sumido.
class DockerEmptyList extends ConsumerWidget {
  const DockerEmptyList({
    super.key,
    required this.loaded,
    required this.title,
    required this.icon,
  });

  /// Os dados desta lista já chegaram ao menos uma vez.
  final bool loaded;

  /// O que dizer quando a lista está mesmo vazia (ou o filtro não achou nada).
  final String title;
  final IconData icon;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    if (loaded) return EmptyStateView(title: title, icon: icon);
    final online = ref.watch(
      dockerProvider.select((s) => s.selectedHost?.online ?? true),
    );
    if (online) {
      return const LoadingStateView(
        message: 'Aguardando os dados deste servidor...',
      );
    }
    return const EmptyStateView(
      title: 'Sem dados deste servidor',
      description:
          'O agente está desconectado. A lista aparece quando ele voltar.',
      icon: Icons.cloud_off,
    );
  }
}
