import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/utils/network_address_utils.dart';
import 'package:netmonitor_app/core/config/server_config.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/external_link.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/utils/github_manifest_submit.dart';
import 'package:netmonitor_app/features/servers/utils/registry_credentials.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/registry_credential_form.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Diálogo de Conexões: o GitHub App (repositórios — ADR 021) e as
/// credenciais de registry (imagens privadas), num lugar só.
Future<void> showDeployConnectionsDialog(BuildContext context) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Conexões com o GitHub',
    subtitle: 'GitHub App para os repositórios; credencial para as imagens',
    maxWidth: 740,
    builder: (_) => const _DeployConnectionsBody(),
  );
}

class _DeployConnectionsBody extends ConsumerStatefulWidget {
  const _DeployConnectionsBody();

  @override
  ConsumerState<_DeployConnectionsBody> createState() =>
      _DeployConnectionsBodyState();
}

class _DeployConnectionsBodyState
    extends ConsumerState<_DeployConnectionsBody> {
  final TextEditingController _orgCtrl = TextEditingController();
  bool _allowWrite = true;
  bool _allowRunners = false;
  bool _creatingManifest = false;

  /// Com uma conexão feita, o formulário de outra fica recolhido.
  bool _showConnectForm = false;
  final Set<int> _busyConnections = <int>{};
  String? _error;
  String? _notice;
  String? _credentialNotice;

  @override
  void dispose() {
    _orgCtrl.dispose();
    super.dispose();
  }

  Future<void> _startGithubManifest() async {
    setState(() {
      _creatingManifest = true;
      _error = null;
      _notice = null;
    });
    try {
      final origin = resolveCentralOrigin(
        ref.read(serverConfigProvider).baseUrl,
      );
      final manifest = await ref
          .read(deploysProvider.notifier)
          .githubManifest(
            origin: origin,
            organization: _orgCtrl.text.trim(),
            allowWrite: _allowWrite,
            allowRunners: _allowRunners,
          );
      if (!mounted) return;
      // Na Web o formulário troca esta página pela do GitHub, que volta a
      // `/deploys/github` com o código; fora dela, abre no navegador.
      final submitted = submitGithubManifestForm(
        actionUrl: manifest.actionUrl,
        manifestJson: manifest.manifest,
      );
      if (!submitted) {
        await openExternalUrl(manifest.actionUrl);
        if (!mounted) return;
        setState(() {
          _creatingManifest = false;
          _notice =
              'Conclua a criação do app no navegador. A conexão aparece aqui '
              'quando o GitHub devolver você para a central.';
        });
      }
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _error = describeError(err, fallback: 'Erro ao gerar manifest GitHub.');
        _creatingManifest = false;
      });
    }
  }

  Future<void> _refreshConnection(DeployGithubConnectionView conn) async {
    setState(() {
      _busyConnections.add(conn.id);
      _error = null;
      _notice = null;
    });
    try {
      final updated = await ref
          .read(deploysProvider.notifier)
          .refreshGithub(conn.id);
      if (!mounted) return;
      setState(
        () => _notice = updated.installed
            ? 'App ${updated.appSlug} (${updated.account}) conferido: '
                  'instalado e pronto.'
            : 'O app ${updated.appSlug} (${updated.account}) ainda não foi '
                  'instalado em nenhum repositório.',
      );
    } catch (err) {
      if (!mounted) return;
      setState(
        () => _error = describeError(
          err,
          fallback: 'Erro ao conferir a conexão com o GitHub.',
        ),
      );
    } finally {
      if (mounted) setState(() => _busyConnections.remove(conn.id));
    }
  }

  Future<void> _removeConnection(DeployGithubConnectionView conn) async {
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Remover o app ${conn.appSlug} de ${conn.account}?',
      message:
          'As aplicações ligadas a ela deixam de ler o repositório e de abrir '
          'o PR do workflow. O app continua existindo no GitHub: para apagá-lo, '
          'use as configurações dele por lá.',
      confirmLabel: 'Remover',
    );
    if (!confirmed || !mounted) return;
    setState(() {
      _busyConnections.add(conn.id);
      _error = null;
      _notice = null;
    });
    try {
      await ref.read(deploysProvider.notifier).removeGithub(conn.id);
    } catch (err) {
      if (!mounted) return;
      setState(
        () => _error = describeError(
          err,
          fallback: 'Erro ao remover a conexão com o GitHub.',
        ),
      );
    } finally {
      if (mounted) setState(() => _busyConnections.remove(conn.id));
    }
  }

  Future<void> _removeCredential(DeployCredentialView cred) async {
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Remover o token ${cred.name}?',
      message:
          'Aplicações e registries que usam este token deixam de autenticar '
          'até receberem outro.',
      confirmLabel: 'Remover',
    );
    if (!confirmed || !mounted) return;
    try {
      await ref.read(deploysProvider.notifier).removeCredential(cred.id);
    } catch (err) {
      if (!mounted) return;
      setState(
        () => _error = describeError(err, fallback: 'Erro ao remover token.'),
      );
    }
  }

  Widget _sectionTitle(String text) {
    return Text(
      text,
      style: context.textTheme.titleSmall?.copyWith(
        fontWeight: FontWeight.w800,
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final deploys = ref.watch(deploysProvider);
    final connections = deploys.githubConnections;
    final formVisible = connections.isEmpty || _showConnectForm;
    final muted = context.textTheme.bodySmall?.copyWith(
      color: context.colorScheme.onSurfaceVariant,
    );

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        _sectionTitle('GitHub App — repositórios'),
        const SizedBox(height: 6),
        Text(
          'Lê os repositórios e abre o PR do workflow. A chave privada nunca '
          'sai da central; o agente recebe apenas tokens de 1h somente leitura.',
          style: muted,
        ),
        const SizedBox(height: 10),
        for (final account in groupGithubConnections(connections))
          Padding(
            padding: const EdgeInsets.only(bottom: 8),
            child: _GithubAccountCard(
              group: account,
              busyIds: _busyConnections,
              onRefresh: _refreshConnection,
              onRemove: _removeConnection,
              onOpenRunners: () {
                Navigator.of(context).pop();
                GoRouter.maybeOf(context)?.go('/deploys/runners');
              },
            ),
          ),
        if (_notice != null) ...<Widget>[
          NestedPanel(tone: SemanticTone.info, child: Text(_notice!)),
          const SizedBox(height: 8),
        ],
        if (_error != null) ...<Widget>[
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
          const SizedBox(height: 8),
        ],
        if (formVisible)
          _ConnectGithubForm(
            orgCtrl: _orgCtrl,
            allowWrite: _allowWrite,
            onAllowWriteChanged: (v) => setState(() => _allowWrite = v),
            allowRunners: _allowRunners,
            onAllowRunnersChanged: (v) => setState(() => _allowRunners = v),
            submitting: _creatingManifest,
            anotherAccount: connections.isNotEmpty,
            onSubmit: _startGithubManifest,
          )
        else
          Align(
            alignment: Alignment.centerLeft,
            child: TextButton.icon(
              onPressed: () => setState(() => _showConnectForm = true),
              icon: const Icon(Icons.add_link, size: 18),
              label: const Text('Conectar outra conta ou organização'),
            ),
          ),
        const Divider(height: 28),
        _sectionTitle('Credenciais de registry — imagens privadas'),
        const SizedBox(height: 6),
        Text(
          'Para conferir e baixar imagens privadas (ghcr.io, Docker Hub…). '
          'Uma por registry e usuário: cadastrar de novo substitui o token.',
          style: muted,
        ),
        const SizedBox(height: 4),
        for (final cred in deploys.credentials)
          ListTile(
            contentPadding: EdgeInsets.zero,
            leading: const Icon(Icons.vpn_key_outlined),
            title: Text(
              cred.name,
              style: const TextStyle(fontWeight: FontWeight.w700),
            ),
            subtitle: Text(
              '${cred.username} · ${credentialRegistryHost(cred)}',
            ),
            trailing: IconButton(
              tooltip: 'Remover credencial',
              color: context.colorScheme.error,
              icon: const Icon(Icons.delete_outline),
              onPressed: () => _removeCredential(cred),
            ),
          ),
        const SizedBox(height: 8),
        if (_credentialNotice != null) ...<Widget>[
          NestedPanel(
            tone: SemanticTone.success,
            child: Text(_credentialNotice!),
          ),
          const SizedBox(height: 8),
        ],
        RegistryCredentialForm(
          onSaved: (saved) => setState(
            () => _credentialNotice = 'Credencial "${saved.name}" salva.',
          ),
        ),
      ],
    );
  }
}

/// Uma conta (ou organização) do GitHub e os apps da central nela — dois
/// apps na mesma conta são uma conta só.
class _GithubAccountCard extends StatelessWidget {
  const _GithubAccountCard({
    required this.group,
    required this.busyIds,
    required this.onRefresh,
    required this.onRemove,
    required this.onOpenRunners,
  });

  final GithubAccountConnections group;
  final Set<int> busyIds;
  final ValueChanged<DeployGithubConnectionView> onRefresh;
  final ValueChanged<DeployGithubConnectionView> onRemove;
  final VoidCallback onOpenRunners;

  @override
  Widget build(BuildContext context) {
    final apps = group.apps;
    return NestedPanel(
      tone: group.allInstalled ? SemanticTone.success : SemanticTone.warning,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Row(
            children: <Widget>[
              Icon(
                group.organization
                    ? Icons.corporate_fare
                    : Icons.person_outline,
                size: 20,
              ),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  group.account,
                  style: context.textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w800,
                  ),
                ),
              ),
              if (group.anyInstalled)
                TextButton.icon(
                  onPressed: onOpenRunners,
                  icon: const Icon(Icons.directions_run_outlined, size: 16),
                  label: const Text('Runners do GitHub'),
                ),
            ],
          ),
          if (apps.length > 1) ...<Widget>[
            const SizedBox(height: 4),
            Text(
              '${apps.length} apps da central nesta conta. Funciona, mas um só '
              'basta: inclua nele os repositórios e remova os outros.',
              style: context.textTheme.bodySmall,
            ),
          ],
          for (final (index, app) in apps.indexed) ...<Widget>[
            if (index > 0)
              const Divider(height: 20)
            else
              const SizedBox(height: 8),
            _GithubAppRow(
              connection: app,
              busy: busyIds.contains(app.id),
              onRefresh: () => onRefresh(app),
              onRemove: () => onRemove(app),
            ),
          ],
        ],
      ),
    );
  }
}

/// Um app: em que pé ele está e o próximo passo, em destaque.
class _GithubAppRow extends StatelessWidget {
  const _GithubAppRow({
    required this.connection,
    required this.busy,
    required this.onRefresh,
    required this.onRemove,
  });

  final DeployGithubConnectionView connection;
  final bool busy;
  final VoidCallback onRefresh;
  final VoidCallback onRemove;

  @override
  Widget build(BuildContext context) {
    final conn = connection;
    final hasInstallUrl = conn.installUrl.isNotEmpty;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        // O nome do app é o que separa dois apps da mesma conta.
        Row(
          children: <Widget>[
            Icon(Icons.apps, size: 18, color: context.colorScheme.primary),
            const SizedBox(width: 6),
            Expanded(
              child: Text(
                conn.appSlug,
                style: context.textTheme.titleSmall?.copyWith(
                  fontWeight: FontWeight.w700,
                ),
              ),
            ),
            if (busy)
              const SizedBox(
                width: 16,
                height: 16,
                child: CircularProgressIndicator(strokeWidth: 2),
              ),
          ],
        ),
        const SizedBox(height: 6),
        Wrap(
          spacing: 6,
          runSpacing: 6,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: <Widget>[
            SemanticChip(
              compact: true,
              tone: conn.installed
                  ? SemanticTone.success
                  : SemanticTone.warning,
              icon: conn.installed
                  ? Icons.check_circle_outline
                  : Icons.pending_outlined,
              label: conn.installed ? 'Conectado' : 'Falta instalar',
            ),
            SemanticChip(
              compact: true,
              tone: conn.canWrite ? SemanticTone.primary : SemanticTone.info,
              icon: conn.canWrite ? Icons.edit_note : Icons.visibility,
              label: conn.canWrite ? 'Lê e abre PR' : 'Só leitura',
            ),
            if (conn.canManageRunners)
              const SemanticChip(
                compact: true,
                tone: SemanticTone.success,
                icon: Icons.directions_run_outlined,
                label: 'Runners',
              ),
          ],
        ),
        if (!conn.installed) ...<Widget>[
          const SizedBox(height: 6),
          Text(
            'O app foi criado. Falta instalá-lo e escolher os repositórios '
            'que a central pode ler.',
            style: context.textTheme.bodySmall,
          ),
        ],
        const SizedBox(height: 8),
        Wrap(
          alignment: WrapAlignment.end,
          spacing: 8,
          runSpacing: 6,
          children: <Widget>[
            if (hasInstallUrl && !conn.installed)
              FilledButton.icon(
                onPressed: busy ? null : () => openExternalUrl(conn.installUrl),
                icon: const Icon(Icons.download_done, size: 16),
                label: const Text('Instalar nos repositórios'),
              ),
            if (hasInstallUrl && conn.installed)
              OutlinedButton.icon(
                onPressed: busy ? null : () => openExternalUrl(conn.installUrl),
                icon: const Icon(Icons.folder_copy_outlined, size: 16),
                label: const Text('Escolher repositórios'),
              ),
            OutlinedButton.icon(
              onPressed: busy ? null : onRefresh,
              icon: const Icon(Icons.refresh, size: 16),
              label: const Text('Conferir'),
            ),
            if (conn.settingsUrl.isNotEmpty)
              IconButton(
                tooltip: 'Configurações do app no GitHub',
                onPressed: () => openExternalUrl(conn.settingsUrl),
                icon: const Icon(Icons.open_in_new, size: 18),
              ),
            IconButton(
              tooltip: 'Remover conexão',
              color: context.colorScheme.error,
              onPressed: busy ? null : onRemove,
              icon: const Icon(Icons.delete_outline, size: 18),
            ),
          ],
        ),
      ],
    );
  }
}

/// O "Conectar GitHub App": os três passos do fluxo e o que se escolhe antes.
class _ConnectGithubForm extends StatelessWidget {
  const _ConnectGithubForm({
    required this.orgCtrl,
    required this.allowWrite,
    required this.onAllowWriteChanged,
    required this.allowRunners,
    required this.onAllowRunnersChanged,
    required this.submitting,
    required this.anotherAccount,
    required this.onSubmit,
  });

  final TextEditingController orgCtrl;
  final bool allowWrite;
  final ValueChanged<bool> onAllowWriteChanged;
  final bool allowRunners;
  final ValueChanged<bool> onAllowRunnersChanged;
  final bool submitting;
  final bool anotherAccount;
  final VoidCallback onSubmit;

  static const List<String> _steps = <String>[
    'No GitHub, confirme o nome do app e clique em "Create GitHub App".',
    'De volta à central, você é levado à instalação: escolha os '
        'repositórios.',
    'Pronto: a conexão aparece aqui como "Conectado".',
  ];

  @override
  Widget build(BuildContext context) {
    return NestedPanel(
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          if (anotherAccount) ...<Widget>[
            Text(
              'Conectar outra conta ou organização',
              style: context.textTheme.titleSmall?.copyWith(
                fontWeight: FontWeight.w700,
              ),
            ),
            const SizedBox(height: 8),
          ],
          for (final (index, step) in _steps.indexed)
            Padding(
              padding: const EdgeInsets.only(bottom: 4),
              child: Text(
                '${index + 1}. $step',
                style: context.textTheme.bodySmall,
              ),
            ),
          const SizedBox(height: 8),
          TextField(
            controller: orgCtrl,
            decoration: const InputDecoration(
              labelText:
                  'Organização GitHub (opcional — deixe em branco para conta pessoal)',
            ),
          ),
          const SizedBox(height: 6),
          // O painel tem cor de fundo: o tile precisa do próprio Material
          // para o toque aparecer.
          Material(
            type: MaterialType.transparency,
            child: SwitchListTile(
              contentPadding: EdgeInsets.zero,
              value: allowWrite,
              title: const Text('Permitir abrir PR do workflow'),
              subtitle: const Text(
                'Sempre em branch própria do NetMonitor, nunca na branch padrão.',
              ),
              onChanged: onAllowWriteChanged,
            ),
          ),
          Material(
            type: MaterialType.transparency,
            child: SwitchListTile(
              contentPadding: EdgeInsets.zero,
              value: allowRunners,
              title: const Text('Permitir gerenciar runners do GitHub'),
              subtitle: const Text(
                'Adiciona a permissão Administration: write para provisionar runners efêmeros.',
              ),
              onChanged: onAllowRunnersChanged,
            ),
          ),
          Align(
            alignment: Alignment.centerRight,
            child: FilledButton.icon(
              onPressed: submitting ? null : onSubmit,
              icon: submitting
                  ? const SizedBox(
                      width: 16,
                      height: 16,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : const Icon(Icons.open_in_new, size: 16),
              label: Text(
                submitting ? 'Abrindo o GitHub…' : 'Conectar GitHub App',
              ),
            ),
          ),
        ],
      ),
    );
  }
}
