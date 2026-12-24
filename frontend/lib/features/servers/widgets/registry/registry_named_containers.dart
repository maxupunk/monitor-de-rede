import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/registry_models.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Quem ainda cita um nome do registry, pela última verificação de imagens.
class RegistryNamedContainers extends StatelessWidget {
  const RegistryNamedContainers({
    super.key,
    required this.namespace,
    required this.containers,
    required this.known,
  });

  final String namespace;
  final List<RegistryNamedContainer> containers;
  final bool known;

  @override
  Widget build(BuildContext context) {
    final style = context.textTheme.bodySmall?.copyWith(
      color: context.colorScheme.onSurface,
    );
    if (!known) {
      return Text(
        'Não dá para saber quais containers usam "$namespace/": informe o '
        'endereço deste registry em Configurações › Servidores.',
        style: style,
      );
    }
    if (containers.isEmpty) {
      return Text(
        'Nenhum container usa "$namespace/", pela última verificação de '
        'imagens.',
        style: style,
      );
    }
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Text(
          '${countNoun(containers.length, 'container usa', 'containers usam')} '
          '"$namespace/":',
          style: style?.copyWith(fontWeight: FontWeight.w700),
        ),
        for (final item in containers)
          Text(
            '• ${item.container} em ${item.host} (${item.image})',
            style: style,
          ),
      ],
    );
  }
}
