import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/providers/databases_provider.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/utils/deploy_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/deploy_application_fields.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/deploy_env_editor.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/deploy_placement_readiness.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/deploy_repository_picker.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/deploy_target_fields.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_history_widgets.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Wizard completo de 3 etapas para automatizar uma stack (`DeploySetupDialog`).
Future<void> showDeploySetupDialog(
  BuildContext context, {
  int? presetApplicationId,
  int? presetProbeId,
  String? presetProject,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Automatizar deploy contínuo',
    subtitle:
        'Passo 1: Repositório · Passo 2: Servidor alvo · Passo 3: Variáveis (.env)',
    maxWidth: 780,
    builder: (_) => _DeploySetupBody(
      presetApplicationId: presetApplicationId,
      presetProbeId: presetProbeId,
      presetProject: presetProject,
    ),
  );
}

class _DeploySetupBody extends ConsumerStatefulWidget {
  const _DeploySetupBody({
    this.presetApplicationId,
    this.presetProbeId,
    this.presetProject,
  });
  final int? presetApplicationId;
  final int? presetProbeId;
  final String? presetProject;

  @override
  ConsumerState<_DeploySetupBody> createState() => _DeploySetupBodyState();
}

class _DeploySetupBodyState extends ConsumerState<_DeploySetupBody>
    with DeployPlacementReadiness<_DeploySetupBody> {
  int _step = 0;

  // Step 1: Application
  int? _existingAppId;
  String _builder = 'netmonitor';
  int? _githubConnectionId;
  int? _credentialId;
  int? _buildProbeId;
  final TextEditingController _appNameCtrl = TextEditingController();
  final TextEditingController _repoCtrl = TextEditingController();
  final TextEditingController _composeFilesCtrl = TextEditingController(
    text: 'docker-compose.yml',
  );
  final TextEditingController _tagVarCtrl = TextEditingController(
    text: 'IMAGE_TAG',
  );
  final String _rollout = 'sequential';

  /// O operador digitou os arquivos: a detecção não os troca.
  bool _composeEditedManually = false;

  // Step 2: Target
  late final DeployTargetDraft _target;

  // Step 3: Initial .env
  String _envContent = '';
  bool _envTouched = false;
  List<DeployEnvTemplateView> _envTemplates = const <DeployEnvTemplateView>[];
  String? _activeEnvTemplateName;
  String? _discoveredRepoKey;

  List<DeployBuildImage> _discoveredImages = const <DeployBuildImage>[];
  List<DeployRepositoryView> _repositories = const <DeployRepositoryView>[];
  DeployReferencesView? _references;
  bool _loadingRepos = false;
  String? _reposError;
  bool _showRepoPicker = true;
  int _repoLoadSeq = 0;
  String? _composeSummary;
  String? _autoFilledAppName;
  String? _autoFilledProject;
  bool _refManuallyEdited = false;
  bool _discovering = false;
  String? _discoveringKey;
  int _discoverSeq = 0;
  bool _saving = false;
  String? _error;

  DeployGithubConnectionView? _preferredConnection(
    List<DeployGithubConnectionView> connections,
  ) {
    if (connections.isEmpty) return null;
    return connections.where((c) => c.installed).firstOrNull ??
        connections.first;
  }

  DeployGithubConnectionView? _connectionById(
    List<DeployGithubConnectionView> connections,
    int? id,
  ) {
    if (id == null) return null;
    for (final c in connections) {
      if (c.id == id) return c;
    }
    return null;
  }

  DeployApplicationView? _applicationById(
    List<DeployApplicationView> applications,
    int? id,
  ) => applications.where((app) => app.id == id).firstOrNull;

  /// Um alvo novo para uma aplicação que já existe (`null`: volta a criar
  /// outra). O que foi preenchido a partir de um repositório escolhido antes
  /// não é dela — nem o projeto, nem o `.env`.
  void _adoptApplication(DeployApplicationView? application) {
    _existingAppId = application?.id;
    _forgetDiscovery();
    _references = null;
    if (!_envTouched) _envContent = '';
    if (_target.project.text.trim() == _autoFilledProject) {
      _target.project.text = '';
    }
    _autoFilledProject = null;
    if (application == null) {
      _syncSuggestedProject();
      return;
    }
    final reference = application.targets.firstOrNull?.reference ?? '';
    if (!_refManuallyEdited && reference.isNotEmpty) {
      _target.reference.text = reference;
    }
  }

  @override
  void initState() {
    super.initState();
    _target = DeployTargetDraft(
      project: widget.presetProject ?? '',
      probeId: widget.presetProbeId,
    );
    final initialDeploys = ref.read(deploysProvider);
    final presetApplication = _applicationById(
      initialDeploys.applications,
      widget.presetApplicationId,
    );
    if (presetApplication != null) {
      _adoptApplication(presetApplication);
      // Já se sabe a aplicação: falta dizer onde ela roda.
      _step = 1;
    }
    final initialConnection = _preferredConnection(
      initialDeploys.githubConnections,
    );
    _githubConnectionId = initialConnection?.id;
    _target.probeId ??= initialDeploys.agents
        .where((a) => a.allowsDeploy)
        .firstOrNull
        ?.id;
    _buildProbeId = initialDeploys.agents
        .where((a) => a.allowsBuild)
        .firstOrNull
        ?.id;

    Future<void>.microtask(() async {
      if (initialConnection != null && initialConnection.installed) {
        _loadRepositories(initialConnection);
      }
      await Future.wait<void>(<Future<void>>[
        ref.read(deploysProvider.notifier).fetchAgents(),
        ref.read(databasesProvider.notifier).fetchConnections(),
      ]);
      if (!mounted) return;
      final deploys = ref.read(deploysProvider);
      if (_githubConnectionId == null && deploys.githubConnections.isNotEmpty) {
        final conn = _preferredConnection(deploys.githubConnections);
        if (conn != null) {
          setState(() => _githubConnectionId = conn.id);
          if (conn.installed) _loadRepositories(conn);
        }
      }
      if (_target.probeId == null) {
        final deployAgent = deploys.agents
            .where((a) => a.allowsDeploy)
            .firstOrNull;
        if (deployAgent != null) {
          setState(() => _target.probeId = deployAgent.id);
        }
      }
      // Só troca a escolha que não serve mais: a lista chega depois de a
      // pessoa já ter começado.
      if (!deploys.agents.any((a) => a.id == _buildProbeId && a.allowsBuild)) {
        final buildAgent = deploys.agents
            .where((a) => a.allowsBuild)
            .firstOrNull;
        if (buildAgent != null) setState(() => _buildProbeId = buildAgent.id);
      }
      if (_step == 1) _checkReadiness();
    });
  }

  Future<void> _loadRepositories(DeployGithubConnectionView connection) async {
    final seq = ++_repoLoadSeq;
    setState(() {
      _loadingRepos = true;
      _reposError = null;
    });
    try {
      final list = await ref
          .read(deploysProvider.notifier)
          .githubRepositories(connectionId: connection.id);
      if (!mounted || seq != _repoLoadSeq) return;
      setState(() {
        _repositories = list;
        _loadingRepos = false;
      });
    } catch (err) {
      if (!mounted || seq != _repoLoadSeq) return;
      setState(() {
        _reposError = describeError(
          err,
          fallback: 'Não foi possível listar os repositórios.',
        );
        _loadingRepos = false;
      });
    }
  }

  Future<void> _loadReferences(String repository) async {
    try {
      final refs = await ref
          .read(deploysProvider.notifier)
          .githubReferences(
            repository: repository,
            connectionId: _githubConnectionId,
            credentialId: _credentialId,
          );
      if (!mounted || _repoCtrl.text.trim() != repository) return;
      setState(() {
        _references = refs;
        if (!_refManuallyEdited && refs.defaultBranch.isNotEmpty) {
          _target.reference.text = refs.defaultBranch;
        }
      });
    } catch (_) {
      // Branches são auxiliares — o campo manual continua funcionando.
    }
  }

  void _syncSuggestedProject() {
    if (_existingAppId != null) return;
    final current = _target.project.text.trim();
    if (current.isNotEmpty && current != _autoFilledProject) return;
    final suggested = suggestComposeProjectName(
      appName: _appNameCtrl.text,
      repository: _repoCtrl.text,
    );
    if (suggested.isNotEmpty) {
      _target.project.text = suggested;
      _autoFilledProject = suggested;
    }
  }

  void _selectRepository(DeployRepositoryView repo) {
    final repoName = repo.fullName.split('/').last;
    final slugName = suggestComposeProjectName(
      appName: repoName,
      repository: repo.fullName,
    );
    setState(() {
      _repoCtrl.text = repo.fullName;
      _showRepoPicker = false;
      _error = null;
      _references = null;
      _composeEditedManually = false;
      _forgetDiscovery();
      if (!_envTouched) {
        _envContent = '';
      }
      if (!_refManuallyEdited && repo.defaultBranch.isNotEmpty) {
        _target.reference.text = repo.defaultBranch;
      }
      if (_appNameCtrl.text.trim().isEmpty ||
          _appNameCtrl.text.trim() == _autoFilledAppName) {
        _appNameCtrl.text = repoName;
        _autoFilledAppName = repoName;
      }
      if ((_target.project.text.trim().isEmpty ||
              _target.project.text.trim() == _autoFilledProject) &&
          slugName.isNotEmpty) {
        _target.project.text = slugName;
        _autoFilledProject = slugName;
      }
    });
    _discoverCompose(reference: repo.defaultBranch);
    _loadReferences(repo.fullName);
  }

  void _onGithubConnectionChanged(
    int? nextId,
    List<DeployGithubConnectionView> connections,
  ) {
    final conn = _connectionById(connections, nextId);
    setState(() {
      _githubConnectionId = nextId;
      _repositories = const <DeployRepositoryView>[];
      _reposError = null;
      _loadingRepos = false;
      _showRepoPicker = true;
      _references = null;
      _forgetDiscovery();
    });
    if (conn != null && conn.installed) {
      _loadRepositories(conn);
    } else {
      _repoLoadSeq++;
    }
  }

  @override
  void dispose() {
    _appNameCtrl.dispose();
    _repoCtrl.dispose();
    _composeFilesCtrl.dispose();
    _tagVarCtrl.dispose();
    _target.dispose();
    super.dispose();
  }

  Future<void> _discoverCompose({String? reference}) async {
    final repo = normalizeGithubRepository(_repoCtrl.text);
    if (repo.isEmpty) return;
    if (repo != _repoCtrl.text.trim()) {
      _repoCtrl.text = repo;
    }
    final effectiveRef = (reference ?? _target.reference.text).trim();
    final repoKey = '$repo@$effectiveRef';
    final seq = ++_discoverSeq;
    setState(() {
      if (repoKey != _discoveredRepoKey) {
        _discoveredRepoKey = null;
        _discoveredImages = const <DeployBuildImage>[];
      }
      _discovering = true;
      _discoveringKey = repoKey;
      _composeSummary = null;
      _error = null;
    });
    try {
      final disc = await ref
          .read(deploysProvider.notifier)
          .githubCompose(
            repository: repo,
            reference: effectiveRef.isEmpty ? null : effectiveRef,
            connectionId: _githubConnectionId,
            credentialId: _credentialId,
          );
      if (!mounted || seq != _discoverSeq) return;
      final summaryParts = <String>[
        if (disc.suggestedFiles.isNotEmpty) disc.suggestedFiles.join(', '),
        if (disc.services.isNotEmpty)
          countNoun(disc.services.length, 'serviço'),
        if (disc.images.isNotEmpty) countNoun(disc.images.length, 'imagem'),
        if (disc.envTemplates.isNotEmpty) disc.envTemplates.first.name,
      ];
      setState(() {
        _discoveredImages = disc.images;
        _envTemplates = disc.envTemplates;
        _discoveredRepoKey = repoKey;
        if (disc.suggestedFiles.isNotEmpty && !_composeEditedManually) {
          _composeFilesCtrl.text = disc.suggestedFiles.join(', ');
        }
        if (disc.imageTagVariable.isNotEmpty) {
          _tagVarCtrl.text = disc.imageTagVariable;
        }
        if (_appNameCtrl.text.trim().isEmpty) {
          final repoName = repo.split('/').last;
          _appNameCtrl.text = repoName;
          _autoFilledAppName = repoName;
        }
        if (_target.project.text.trim().isEmpty) {
          final slugName = repo.split('/').last.toLowerCase();
          _target.project.text = slugName;
          _autoFilledProject = slugName;
        }
        if (!_envTouched &&
            _envContent.trim().isEmpty &&
            disc.envTemplates.isNotEmpty) {
          _envContent = disc.envTemplates.first.content;
          _activeEnvTemplateName = disc.envTemplates.first.name;
        }
        _composeSummary = summaryParts.isNotEmpty
            ? 'Detectado: ${summaryParts.join(' · ')}'
            : (disc.notes.isNotEmpty ? disc.notes.first : null);
        if (_composeEditedManually && _composeSummary != null) {
          _composeSummary =
              '$_composeSummary. Mantive os arquivos compose que você digitou.';
        }
        _discovering = false;
      });
    } catch (err) {
      if (!mounted || seq != _discoverSeq) return;
      setState(() {
        _error = describeError(
          err,
          fallback: 'Erro ao inspecionar repositório.',
        );
        _discovering = false;
      });
    }
  }

  void _ensureEnvTemplatesForStep() {
    if (_existingAppId != null) return;
    final repo = _repoCtrl.text.trim();
    if (repo.isEmpty) return;
    final effectiveRef = _target.reference.text.trim();
    final repoKey = '$repo@$effectiveRef';
    if (_discovering && _discoveringKey == repoKey) return;
    if (_discoveredRepoKey != repoKey) {
      _discoverCompose(reference: effectiveRef);
    }
  }

  void _checkReadiness() =>
      checkReadiness(probeId: _target.probeId, project: _target.project.text);

  /// O que foi detectado é de outro repositório (ou conexão): nada disso pode
  /// seguir para o envio, nem uma resposta que ainda esteja a caminho.
  void _forgetDiscovery() {
    _discoverSeq++;
    _discovering = false;
    _discoveringKey = null;
    _discoveredRepoKey = null;
    _discoveredImages = const <DeployBuildImage>[];
    _composeSummary = null;
    _envTemplates = const <DeployEnvTemplateView>[];
    _activeEnvTemplateName = null;
  }

  Future<void> _submit() async {
    final normalizedRepo = normalizeGithubRepository(_repoCtrl.text);
    if (_existingAppId == null && normalizedRepo.isEmpty) {
      setState(() {
        _step = 0;
        _error = 'Informe ou selecione o repositório (dono/repo) no passo 1.';
      });
      return;
    }
    if (_existingAppId == null && normalizedRepo != _repoCtrl.text.trim()) {
      _repoCtrl.text = normalizedRepo;
    }
    _syncSuggestedProject();
    final deploys = ref.read(deploysProvider);
    final validProbeId =
        deploys.agents.any((a) => a.id == _target.probeId && a.allowsDeploy)
        ? _target.probeId
        : null;
    if (validProbeId == null) {
      setState(() {
        _step = 1;
        _error =
            'Escolha um servidor alvo com permissão "deploy" habilitada no passo 2.';
      });
      return;
    }
    if (_target.project.text.trim().isEmpty) {
      setState(() {
        _step = 1;
        _error =
            'Informe o nome do projeto Docker Compose no passo 2 (ex.: minha-app).';
      });
      return;
    }
    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      final appName = _appNameCtrl.text.trim().isNotEmpty
          ? _appNameCtrl.text.trim()
          : normalizedRepo.split('/').last;
      final slug = sanitizeFileSlug(appName, fallback: 'app')
          .replaceAll(RegExp(r'[^a-z0-9-]+'), '-')
          .replaceAll(RegExp(r'^[-]+|[-]+$'), '');

      await ref
          .read(deploysProvider.notifier)
          .setup(
            DeploySetupInput(
              applicationId: _existingAppId,
              application: _existingAppId != null
                  ? null
                  : DeployApplicationInput(
                      name: appName,
                      slug: slug.isEmpty ? 'app' : slug,
                      repository: normalizedRepo,
                      credentialId: _credentialId,
                      githubConnectionId: _githubConnectionId,
                      composeFiles: parseComposeFiles(_composeFilesCtrl.text),
                      imageTagVariable: _tagVarCtrl.text.trim(),
                      images: _builder == 'netmonitor'
                          ? _discoveredImages
                          : const <DeployBuildImage>[],
                      rollout: _rollout,
                      builder: _builder,
                      buildProbeId: _builder == 'netmonitor'
                          ? _buildProbeId
                          : null,
                    ),
              target: _target.toInput(probeId: validProbeId),
              env: _envContent.trim().isEmpty ? null : _envContent,
            ),
          );
      if (!mounted) return;
      final messenger = ScaffoldMessenger.of(context);
      final existing = _applicationById(deploys.applications, _existingAppId);
      Navigator.of(context).pop();
      messenger.showSnackBar(
        SnackBar(
          content: Text(
            deploySetupNextStep(
              builder: existing?.builder ?? _builder,
              pushReachesCentral:
                  (existing == null
                      ? _githubConnectionId
                      : existing.githubConnectionId) !=
                  null,
              requiresApproval: _target.requiresApproval,
              reference: _target.reference.text.trim(),
            ),
          ),
        ),
      );
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _error = describeError(err, fallback: 'Erro ao configurar deploy.');
        _saving = false;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final deploys = ref.watch(deploysProvider);
    final dbConnections = ref.watch(databasesProvider).connections;
    final safeExistingAppId =
        deploys.applications.any((a) => a.id == _existingAppId)
        ? _existingAppId
        : null;
    final safeGithubConnectionId =
        deploys.githubConnections.any((c) => c.id == _githubConnectionId)
        ? _githubConnectionId
        : null;
    final activeGithubConnection = _connectionById(
      deploys.githubConnections,
      safeGithubConnectionId,
    );
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        SegmentedButton<int>(
          showSelectedIcon: false,
          style: SegmentedButton.styleFrom(
            visualDensity: VisualDensity.compact,
            padding: const EdgeInsets.symmetric(horizontal: 8),
          ),
          segments: const <ButtonSegment<int>>[
            ButtonSegment<int>(
              value: 0,
              label: Text('1. Origem', maxLines: 1, softWrap: false),
            ),
            ButtonSegment<int>(
              value: 1,
              label: Text('2. Alvo', maxLines: 1, softWrap: false),
            ),
            ButtonSegment<int>(
              value: 2,
              label: Text('3. .env', maxLines: 1, softWrap: false),
            ),
          ],
          selected: <int>{_step},
          onSelectionChanged: (set) {
            setState(() {
              _step = set.first;
              _error = null;
              if (_step == 1) _syncSuggestedProject();
            });
            if (_step == 1) _checkReadiness();
            if (_step == 2) _ensureEnvTemplatesForStep();
          },
        ),
        const SizedBox(height: 14),

        if (_step == 0) ...<Widget>[
          if (deploys.applications.isNotEmpty) ...<Widget>[
            AppDropdownFormField<int?>(
              initialValue: safeExistingAppId,
              decoration: const InputDecoration(labelText: 'Aplicação'),
              items: <DropdownMenuItem<int?>>[
                const DropdownMenuItem<int?>(
                  value: null,
                  child: Text(
                    'Criar nova aplicação',
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
                ...deploys.applications.map(
                  (a) => DropdownMenuItem<int?>(
                    value: a.id,
                    child: Text(
                      '${a.name} (${a.repository})',
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                ),
              ],
              onChanged: (v) => setState(
                () => _adoptApplication(
                  _applicationById(deploys.applications, v),
                ),
              ),
            ),
            const SizedBox(height: 12),
          ],
          if (_existingAppId == null) ...<Widget>[
            DeployBuilderChoice(
              builder: _builder,
              onChanged: (value) => setState(() => _builder = value),
            ),
            const SizedBox(height: 12),
            if (deploys.githubConnections.isNotEmpty) ...<Widget>[
              DeployGithubConnectionField(
                connections: deploys.githubConnections,
                value: safeGithubConnectionId,
                onChanged: (v) =>
                    _onGithubConnectionChanged(v, deploys.githubConnections),
              ),
              const SizedBox(height: 10),
            ],
            InlineFieldActionRow(
              field: TextField(
                controller: _repoCtrl,
                onChanged: (value) {
                  final normalized = normalizeGithubRepository(value);
                  if (normalized != value.trim() &&
                      value.trim().contains('github.com')) {
                    _repoCtrl.value = TextEditingValue(
                      text: normalized,
                      selection: TextSelection.collapsed(
                        offset: normalized.length,
                      ),
                    );
                  }
                  setState(() {
                    _showRepoPicker = true;
                    _forgetDiscovery();
                    _error = null;
                  });
                },
                decoration: InputDecoration(
                  labelText: 'Repositório (dono/repo)',
                  hintText: activeGithubConnection != null
                      ? 'Busque ou escolha um repositório abaixo'
                      : 'minha-org/meu-app',
                  prefixIcon: activeGithubConnection != null
                      ? const Icon(Icons.search, size: 18)
                      : null,
                  suffixIcon: _repoCtrl.text.isNotEmpty
                      ? IconButton(
                          tooltip: 'Limpar',
                          icon: const Icon(Icons.close, size: 18),
                          onPressed: () => setState(() {
                            _repoCtrl.clear();
                            _showRepoPicker = true;
                            _forgetDiscovery();
                          }),
                        )
                      : null,
                ),
              ),
              action: OutlinedButton.icon(
                onPressed: _discovering || _repoCtrl.text.trim().isEmpty
                    ? null
                    : () {
                        _discoverCompose();
                        _loadReferences(_repoCtrl.text.trim());
                      },
                icon: _discovering
                    ? const SizedBox(
                        width: 15,
                        height: 15,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.search, size: 16),
                label: const Text('Detectar'),
              ),
            ),
            if (activeGithubConnection != null) ...<Widget>[
              const SizedBox(height: 8),
              DeployRepositoryPicker(
                repositories: _repositories,
                query: _repoCtrl.text,
                selectedRepository: _repoCtrl.text,
                loading: _loadingRepos,
                error: _reposError,
                expanded: _showRepoPicker,
                accountLabel: activeGithubConnection.account,
                connectionInstalled: activeGithubConnection.installed,
                onSelect: _selectRepository,
                onRefresh: () => _loadRepositories(activeGithubConnection),
                onToggleExpanded: () =>
                    setState(() => _showRepoPicker = !_showRepoPicker),
              ),
            ],
            if (_composeSummary != null) ...<Widget>[
              const SizedBox(height: 8),
              NestedPanel(
                tone: SemanticTone.info,
                child: Text(
                  _composeSummary!,
                  style: context.textTheme.bodySmall,
                ),
              ),
            ],
            const SizedBox(height: 10),
            TextField(
              controller: _appNameCtrl,
              onChanged: (_) => _syncSuggestedProject(),
              decoration: const InputDecoration(labelText: 'Nome da aplicação'),
            ),
            const SizedBox(height: 10),
            TextField(
              controller: _composeFilesCtrl,
              onChanged: (value) =>
                  _composeEditedManually = value.trim().isNotEmpty,
              decoration: const InputDecoration(
                labelText: 'Arquivos Compose (separados por vírgula)',
              ),
            ),
            const SizedBox(height: 10),
            if (_builder == 'netmonitor')
              DeployBuildAgentField(
                agents: deploys.agents,
                value: _buildProbeId,
                onChanged: (v) => setState(() => _buildProbeId = v),
              ),
            if (deploys.agentsError != null) ...<Widget>[
              const SizedBox(height: 10),
              InlineErrorPanel(
                message: deploys.agentsError!,
                onRetry: ref.read(deploysProvider.notifier).fetchAgents,
              ),
            ],
          ],
        ] else if (_step == 1) ...<Widget>[
          if (deploys.agentsError != null) ...<Widget>[
            InlineErrorPanel(
              message: deploys.agentsError!,
              onRetry: ref.read(deploysProvider.notifier).fetchAgents,
            ),
            const SizedBox(height: 10),
          ],
          DeployTargetFields(
            draft: _target,
            agents: deploys.agents,
            databases: dbConnections,
            branches: _references?.branches ?? const <String>[],
            showVulnerabilityPolicy:
                (_applicationById(
                      deploys.applications,
                      _existingAppId,
                    )?.builder ??
                    _builder) ==
                'netmonitor',
            onChanged: () => setState(() => _error = null),
            onPlacementChanged: clearReadiness,
            onProjectSubmitted: _checkReadiness,
            onReferenceEdited: () => _refManuallyEdited = true,
          ),
          buildReadiness(onRetry: _checkReadiness),
        ] else ...<Widget>[
          DeployEnvStepEditor(
            content: _envContent,
            templates: _envTemplates,
            activeTemplateName: _activeEnvTemplateName,
            loadingTemplates: _discovering,
            hasRepository:
                _existingAppId == null && _repoCtrl.text.trim().isNotEmpty,
            onContentChanged: (value) {
              _envTouched = true;
              _envContent = value;
            },
            onSelectTemplate: (tpl) => setState(() {
              _envTouched = false;
              _envContent = tpl.content;
              _activeEnvTemplateName = tpl.name;
            }),
            onClear: () => setState(() {
              _envTouched = true;
              _envContent = '';
              _activeEnvTemplateName = null;
            }),
            onReloadTemplates:
                _existingAppId == null && _repoCtrl.text.trim().isNotEmpty
                ? () {
                    if (_envContent.trim().isEmpty) _envTouched = false;
                    _discoverCompose(reference: _target.reference.text.trim());
                  }
                : null,
          ),
        ],

        if (_error != null) ...<Widget>[
          const SizedBox(height: 12),
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
        ],
        const SizedBox(height: 16),
        Row(
          mainAxisAlignment: MainAxisAlignment.spaceBetween,
          children: <Widget>[
            if (_step > 0)
              TextButton(
                onPressed: () => setState(() => _step--),
                child: const Text('Voltar'),
              )
            else
              const SizedBox.shrink(),
            if (_step < 2)
              FilledButton(
                onPressed: () {
                  setState(() {
                    _step++;
                    _error = null;
                    if (_step == 1) _syncSuggestedProject();
                  });
                  if (_step == 1) _checkReadiness();
                  if (_step == 2) _ensureEnvTemplatesForStep();
                },
                child: const Text('Próximo'),
              )
            else
              FilledButton.icon(
                onPressed: _saving || _discovering ? null : _submit,
                icon: const Icon(Icons.rocket_launch),
                label: Text(
                  _discovering
                      ? 'Lendo o repositório…'
                      : 'Concluir configuração',
                ),
              ),
          ],
        ),
      ],
    );
  }
}
