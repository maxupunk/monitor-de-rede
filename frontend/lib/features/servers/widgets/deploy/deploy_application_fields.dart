import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';

/// Campos da aplicação de deploy usados pelo assistente e pela edição.

/// `docker-compose.yml, docker-compose.prod.yml` → a lista que o backend lê.
List<String> parseComposeFiles(String raw) {
  final files = raw
      .split(',')
      .map((file) => file.trim())
      .where((file) => file.isNotEmpty)
      .toList(growable: false);
  return files.isEmpty ? const <String>['docker-compose.yml'] : files;
}

/// Quem compila as imagens: o NetMonitor ou o GitHub Actions.
class DeployBuilderChoice extends StatelessWidget {
  const DeployBuilderChoice({
    super.key,
    required this.builder,
    required this.onChanged,
  });

  final String builder;
  final ValueChanged<String> onChanged;

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        ChoiceCard(
          title: 'O NetMonitor compila (recomendado)',
          subtitle: 'O push chega, o builder isolado compila, escaneia e sobe.',
          icon: Icons.build_outlined,
          selected: builder == 'netmonitor',
          badge: 'Recomendado',
          onTap: () => onChanged('netmonitor'),
        ),
        const SizedBox(height: 8),
        ChoiceCard(
          title: 'O GitHub Actions compila',
          subtitle: 'Workflow publica no ghcr.io e avisa a central via OIDC.',
          icon: Icons.code,
          selected: builder == 'github_actions',
          onTap: () => onChanged('github_actions'),
        ),
      ],
    );
  }
}

/// A conexão do GitHub App que lê o repositório (ou nenhuma).
class DeployGithubConnectionField extends StatelessWidget {
  const DeployGithubConnectionField({
    super.key,
    required this.connections,
    required this.value,
    required this.onChanged,
  });

  final List<DeployGithubConnectionView> connections;
  final int? value;
  final ValueChanged<int?> onChanged;

  @override
  Widget build(BuildContext context) {
    final safeValue = connections.any((c) => c.id == value) ? value : null;
    return AppDropdownFormField<int?>(
      key: ValueKey<int?>(safeValue),
      initialValue: safeValue,
      decoration: const InputDecoration(labelText: 'Conexão GitHub App'),
      items: <DropdownMenuItem<int?>>[
        const DropdownMenuItem<int?>(
          value: null,
          child: Text('Sem GitHub App', overflow: TextOverflow.ellipsis),
        ),
        ...connections.map(
          (c) => DropdownMenuItem<int?>(
            value: c.id,
            child: Text(
              '${c.account} (${c.appSlug})',
              overflow: TextOverflow.ellipsis,
            ),
          ),
        ),
      ],
      onChanged: onChanged,
    );
  }
}

/// O agente que compila as imagens (permissão `build`).
class DeployBuildAgentField extends StatelessWidget {
  const DeployBuildAgentField({
    super.key,
    required this.agents,
    required this.value,
    required this.onChanged,
    this.automaticLabel,
  });

  final List<DeployAgentView> agents;
  final int? value;
  final ValueChanged<int?> onChanged;

  /// Rótulo da opção sem agente fixo; sem ele, a opção não é oferecida.
  final String? automaticLabel;

  @override
  Widget build(BuildContext context) {
    final known = agents.any((a) => a.id == value);
    final keepsUnknown = automaticLabel != null && value != null && !known;
    final safeValue = known || keepsUnknown ? value : null;
    return AppDropdownFormField<int?>(
      key: ValueKey<(int?, int)>((safeValue, agents.length)),
      initialValue: safeValue,
      decoration: const InputDecoration(
        labelText: 'Agente builder (permissão build)',
      ),
      items: <DropdownMenuItem<int?>>[
        if (automaticLabel != null)
          DropdownMenuItem<int?>(
            value: null,
            child: Text(automaticLabel!, overflow: TextOverflow.ellipsis),
          ),
        if (keepsUnknown)
          DropdownMenuItem<int?>(
            value: value,
            child: Text(
              'Agente #$value (atual)',
              overflow: TextOverflow.ellipsis,
            ),
          ),
        ...agents.map(
          (a) => DropdownMenuItem<int?>(
            value: a.id,
            enabled: a.allowsBuild,
            child: Text(
              '${a.name}${!a.allowsBuild ? ' (sem permissão build)' : ''}',
              overflow: TextOverflow.ellipsis,
            ),
          ),
        ),
      ],
      onChanged: onChanged,
    );
  }
}
