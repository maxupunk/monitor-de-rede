import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';

/// Credenciais de registry e conexões do GitHub: as regras que as telas
/// compartilham, espelhando o backend (`reference::normalize_registry_host` e
/// `deploys::access::registry_auth_for`).

/// O GitHub Container Registry — o registry padrão de uma credencial.
const String githubContainerRegistry = 'ghcr.io';

const String _dockerHubRegistry = 'docker.io';

/// O host do registry como a central o compara: sem esquema, sem barra
/// final, minúsculo, com os apelidos do Docker Hub reduzidos a `docker.io`.
String normalizeRegistryHost(String? raw) {
  var host = (raw ?? '').trim().toLowerCase();
  for (final scheme in const <String>['https://', 'http://']) {
    if (host.startsWith(scheme)) host = host.substring(scheme.length);
  }
  host = host.replaceFirst(RegExp(r'/+$'), '');
  return switch (host) {
    '' ||
    'docker.io' ||
    'index.docker.io' ||
    'registry-1.docker.io' ||
    'registry.hub.docker.com' => _dockerHubRegistry,
    _ => host,
  };
}

/// O host de uma credencial (sem registry gravado, vale o `ghcr.io`).
String credentialRegistryHost(DeployCredentialView credential) {
  final raw = credential.registry?.trim() ?? '';
  return normalizeRegistryHost(raw.isEmpty ? githubContainerRegistry : raw);
}

/// A credencial que a central usa para [registry] quando nada a fixa: a de
/// menor id entre as do mesmo host — a mesma escolha do backend.
DeployCredentialView? credentialForRegistry(
  Iterable<DeployCredentialView> credentials,
  String registry,
) {
  final target = normalizeRegistryHost(registry);
  DeployCredentialView? chosen;
  for (final credential in credentials) {
    if (credentialRegistryHost(credential) != target) continue;
    if (chosen == null || credential.id < chosen.id) chosen = credential;
  }
  return chosen;
}

/// A credencial que um novo cadastro de ([registry], [username]) substitui,
/// em vez de criar uma segunda que a central nunca usaria.
DeployCredentialView? credentialToReplace(
  Iterable<DeployCredentialView> credentials, {
  required String registry,
  required String username,
}) {
  final target = normalizeRegistryHost(registry);
  final user = username.trim().toLowerCase();
  for (final credential in credentials) {
    if (credentialRegistryHost(credential) == target &&
        credential.username.trim().toLowerCase() == user) {
      return credential;
    }
  }
  return null;
}

/// O dono da imagem no registry — no GHCR, o login ou a organização.
/// `ghcr.io/maxupunk/api:latest` → `maxupunk`.
String? registryNamespaceOf(String image) {
  final withoutDigest = image.trim().split('@').first;
  final parts = withoutDigest.split('/');
  if (parts.length < 3) return null;
  final owner = parts[1].trim();
  return owner.isEmpty ? null : owner;
}

/// Nome dado a uma credencial cadastrada pela tela (`ghcr.io · maxupunk`).
String defaultCredentialName(String registry, String username) =>
    '${normalizeRegistryHost(registry)} · ${username.trim()}';

/// Onde se cria o token de leitura do registry, quando há um lugar conhecido.
/// No GHCR o link já marca o escopo `read:packages`.
({String url, String label})? registryTokenCreation(String registry) {
  return switch (normalizeRegistryHost(registry)) {
    githubContainerRegistry => (
      url:
          'https://github.com/settings/tokens/new'
          '?scopes=read:packages&description=NetMonitor%20(ghcr.io)',
      label: 'Criar token no GitHub',
    ),
    _dockerHubRegistry => (
      url: 'https://app.docker.com/settings/personal-access-tokens',
      label: 'Criar token no Docker Hub',
    ),
    _ => null,
  };
}

/// Como o registry chama o token de leitura, para a tela falar a língua dele.
String registryTokenHint(String registry) {
  return switch (normalizeRegistryHost(registry)) {
    githubContainerRegistry =>
      'Token clássico (PAT) com o escopo read:packages. O GitHub App não '
          'autentica no ghcr.io.',
    _dockerHubRegistry => 'Token de acesso do Docker Hub, só leitura.',
    _ => 'Usuário e senha (ou token) de leitura deste registry.',
  };
}

/// Os apps da central numa mesma conta ou organização do GitHub.
@immutable
class GithubAccountConnections {
  const GithubAccountConnections({
    required this.account,
    required this.organization,
    required this.apps,
  });

  final String account;
  final bool organization;
  final List<DeployGithubConnectionView> apps;

  bool get allInstalled => apps.every((app) => app.installed);
  bool get anyInstalled => apps.any((app) => app.installed);
}

/// Agrupa as conexões por conta (na ordem em que aparecem): dois apps na
/// mesma conta são uma conta só na tela.
List<GithubAccountConnections> groupGithubConnections(
  Iterable<DeployGithubConnectionView> connections,
) {
  final byAccount = <String, List<DeployGithubConnectionView>>{};
  for (final connection in connections) {
    byAccount
        .putIfAbsent(
          connection.account.trim().toLowerCase(),
          () => <DeployGithubConnectionView>[],
        )
        .add(connection);
  }
  return <GithubAccountConnections>[
    for (final apps in byAccount.values)
      GithubAccountConnections(
        account: apps.first.account,
        organization: apps.first.organization,
        apps: List<DeployGithubConnectionView>.unmodifiable(apps),
      ),
  ];
}
