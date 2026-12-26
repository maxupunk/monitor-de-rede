import 'dart:math' as math;

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/form_validators.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/servers/models/agent_models.dart';
import 'package:netmonitor_app/features/servers/models/ci_runner_models.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/providers/agents_provider.dart';
import 'package:netmonitor_app/features/servers/providers/ci_runners_provider.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/utils/ci_runner_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_diagnostics_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_host_limits_sheet.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_pool_wizard_capacity_step.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_pool_wizard_server_step.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_readiness_panel.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_workflow_snippet.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/deploy_repository_picker.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Assistente de 4 etapas para criar um pool de self-hosted runners (ADR 029).
Future<RunnerPoolView?> showRunnerPoolWizardDialog(
  BuildContext context, {
  int? presetAgentId,
  int? presetConnectionId,
}) {
  return showAdaptiveFormSheet<RunnerPoolView>(
    context: context,
    title: 'Novo pool de runners do GitHub',
    subtitle:
        'Passo 1: Servidor · Passo 2: Repositório · Passo 3: Rótulos · Passo 4: Conferência',
    maxWidth: 780,
    builder: (_) => RunnerPoolWizardBody(
      presetAgentId: presetAgentId,
      presetConnectionId: presetConnectionId,
    ),
  );
}

/// Corpo do assistente em 4 etapas (exposto para testes de widget).
class RunnerPoolWizardBody extends ConsumerStatefulWidget {
  const RunnerPoolWizardBody({
    super.key,
    this.presetAgentId,
    this.presetConnectionId,
    this.presetRepository,
    this.initialStep = 0,
  });

  final int? presetAgentId;
  final int? presetConnectionId;
  final String? presetRepository;
  final int initialStep;

  @override
  ConsumerState<RunnerPoolWizardBody> createState() =>
      _RunnerPoolWizardBodyState();
}

class _RunnerPoolWizardBodyState extends ConsumerState<RunnerPoolWizardBody> {
  static const List<String> _stepTitles = <String>[
    'Servidor',
    'Repositório',
    'Rótulos e capacidade',
    'Conferência',
  ];
  static const double _defaultDockerCpus = 2.0;
  static const double _defaultNativeCpus = 4.0;
  static const String _defaultDockerMemory = '4g';
  static const String _defaultNativeMemory = '8g';

  late int _step;
  int? _agentId;
  int? _connectionId;

  final TextEditingController _repoSearchCtrl = TextEditingController();
  final TextEditingController _nameCtrl = TextEditingController();
  final TextEditingController _cpusCtrl = TextEditingController(text: '2');
  final TextEditingController _memoryCtrl = TextEditingController(text: '4g');

  List<DeployRepositoryView> _repositories = const <DeployRepositoryView>[];
  bool _loadingRepos = false;
  String? _reposError;
  bool _showRepoPicker = true;
  int _repoLoadSeq = 0;

  String _repository = '';
  bool _nameEditedManually = false;
  bool _resourcesEditedManually = false;
  bool _archLabelSeeded = false;

  final List<String> _customLabels = <String>[];
  String _runtime = 'docker';
  String _scalingMode = 'fixed';
  int _desiredRunners = 1;
  bool _toolCache = false;
  bool _acknowledgePublic = false;

  RunnerReadinessView? _readiness;
  bool _checkingReadiness = false;
  int _readinessSeq = 0;
  String? _busyActionKey;
  bool _creating = false;
  RunnerPoolView? _createdPool;
  String? _error;

  String _runtimeForAgent(AgentView agent) {
    if (agent.host.isWindows && agent.host.policy.contains('runner_native')) {
      return 'native';
    }
    if (agent.host.isWindows && !agent.host.docker.available) {
      return 'native';
    }
    return 'docker';
  }

  bool _isAgentEligible(AgentView agent, CiRunnersState runnersState) {
    if (!agent.connected) return false;
    final canDocker =
        agent.host.docker.available && agent.host.policy.contains('runner');
    final canNative =
        agent.host.isWindows && agent.host.policy.contains('runner_native');
    if (!canDocker && !canNative) return false;
    final hostLimits = runnersState.hostFor(agent.id);
    if (hostLimits != null && hostLimits.maxRunners <= 0) {
      return false;
    }
    return true;
  }

  RunnerHostView _currentHostLimits(
    CiRunnersState runnersState,
    List<AgentView> agents,
  ) {
    if (_agentId == null) {
      return const RunnerHostView(
        agentId: 0,
        agentName: '',
        agentOnline: false,
        maxRunners: kDefaultHostMaxRunners,
      );
    }
    return effectiveRunnerHostLimits(
      _agentId!,
      hosts: runnersState.hosts,
      agents: agents,
      pools: runnersState.pools,
    );
  }

  AgentView? _selectedAgent(List<AgentView> agents) {
    if (_agentId == null) return null;
    for (final a in agents) {
      if (a.id == _agentId) return a;
    }
    return null;
  }

  DeployGithubConnectionView? _preferredConnection(
    List<DeployGithubConnectionView> connections,
  ) {
    if (connections.isEmpty) return null;
    return connections
            .where((c) => c.installed && c.canManageRunners)
            .firstOrNull ??
        connections.where((c) => c.installed).firstOrNull ??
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

  @override
  void initState() {
    super.initState();
    _step = widget.initialStep.clamp(0, 3);
    _agentId = widget.presetAgentId;
    _connectionId = widget.presetConnectionId;
    if (widget.presetRepository != null &&
        widget.presetRepository!.trim().isNotEmpty) {
      _repository = normalizeGithubRepository(widget.presetRepository!);
      _repoSearchCtrl.text = _repository;
    }

    final initialAgents = ref.read(agentsProvider).agents;
    final initialRunners = ref.read(ciRunnersProvider);
    _agentId ??= initialAgents
        .where((a) => _isAgentEligible(a, initialRunners))
        .firstOrNull
        ?.id;
    _seedDefaultsForAgent(_selectedAgent(initialAgents), initialRunners);

    final initialConns = ref.read(deploysProvider).githubConnections;
    final initialConn =
        _connectionById(initialConns, _connectionId) ??
        _preferredConnection(initialConns);
    _connectionId = initialConn?.id;

    Future<void>.microtask(_bootstrap);
  }

  Future<void> _bootstrap() async {
    final agentsState = ref.read(agentsProvider);
    final deploysState = ref.read(deploysProvider);
    final runnersState = ref.read(ciRunnersProvider);

    final tasks = <Future<void>>[];
    if (!agentsState.loaded && agentsState.agents.isEmpty) {
      tasks.add(ref.read(agentsProvider.notifier).fetchAgents());
    }
    if (deploysState.overview == null) {
      tasks.add(ref.read(deploysProvider.notifier).fetchOverview());
    }
    if (!runnersState.loaded && !runnersState.loading) {
      tasks.add(ref.read(ciRunnersProvider.notifier).fetchPools());
    }
    if (tasks.isNotEmpty) {
      await Future.wait<void>(tasks);
    }
    if (!mounted) return;

    final agents = ref.read(agentsProvider).agents;
    final conns = ref.read(deploysProvider).githubConnections;
    final nextRunners = ref.read(ciRunnersProvider);

    setState(() {
      _agentId ??= agents
          .where((a) => _isAgentEligible(a, nextRunners))
          .firstOrNull
          ?.id;
      _seedDefaultsForAgent(_selectedAgent(agents), nextRunners);
      _connectionId ??= _preferredConnection(conns)?.id;
      _syncSuggestedName(agents);
    });

    final conn = _connectionById(conns, _connectionId);
    if (conn != null && conn.installed) {
      await _loadRepositories(conn);
    }
    if (!mounted) return;
    if (_step == 3) {
      await _runReadiness();
    }
  }

  void _seedDefaultsForAgent(AgentView? agent, CiRunnersState runnersState) {
    if (agent == null) return;
    final nextRuntime = _runtimeForAgent(agent);
    if (!_archLabelSeeded) {
      _archLabelSeeded = true;
      _runtime = nextRuntime;
      if (nextRuntime == 'native') {
        _scalingMode = 'on_demand';
        _desiredRunners = 1;
        _toolCache = true;
      } else {
        _scalingMode = 'fixed';
        _toolCache = false;
        final archLabel = suggestRunnerArchLabel(agent.host.arch);
        if (!_customLabels.contains(archLabel)) {
          _customLabels.add(archLabel);
        }
      }
    }
    _applyResourceDefaultsForHost(agent.id, runnersState);
  }

  void _applyResourceDefaultsForHost(int agentId, CiRunnersState runnersState) {
    final host = runnersState.hostFor(agentId);
    final maxRunners = host?.maxRunners ?? kDefaultHostMaxRunners;
    if (maxRunners > 0 && _desiredRunners > maxRunners) {
      _desiredRunners = maxRunners;
    }
    if (_resourcesEditedManually) return;
    final isNative = _runtime == 'native';
    final defaultCpus = isNative ? _defaultNativeCpus : _defaultDockerCpus;
    final defaultMemory = isNative
        ? _defaultNativeMemory
        : _defaultDockerMemory;
    if (host?.cpus != null) {
      final effectiveCpu = math.min(defaultCpus, host!.cpus!);
      _cpusCtrl.text = formatDecimal(effectiveCpu, maxDigits: 2);
    } else {
      _cpusCtrl.text = isNative ? '4' : '2';
    }
    final defaultMemBytes = FormValidators.parseDockerMemoryBytes(
      defaultMemory,
    )!;
    final hostMemBytes = FormValidators.parseDockerMemoryBytes(host?.memory);
    if (host?.memory != null &&
        hostMemBytes != null &&
        hostMemBytes < defaultMemBytes) {
      _memoryCtrl.text = host!.memory!;
    } else {
      _memoryCtrl.text = defaultMemory;
    }
  }

  void _syncSuggestedName(List<AgentView> agents) {
    if (_nameEditedManually) return;
    final agent = _selectedAgent(agents);
    if (_repository.isEmpty || agent == null) return;
    _nameCtrl.text = suggestRunnerPoolName(_repository, agent.name);
  }

  @override
  void dispose() {
    _repoSearchCtrl.dispose();
    _nameCtrl.dispose();
    _cpusCtrl.dispose();
    _memoryCtrl.dispose();
    super.dispose();
  }

  Future<void> _loadRepositories(DeployGithubConnectionView conn) async {
    final seq = ++_repoLoadSeq;
    setState(() {
      _loadingRepos = true;
      _reposError = null;
    });
    try {
      final list = await ref
          .read(deploysProvider.notifier)
          .githubRepositories(connectionId: conn.id);
      if (!mounted || seq != _repoLoadSeq) return;
      setState(() {
        _repositories = list;
        _loadingRepos = false;
      });
    } catch (err) {
      if (!mounted || seq != _repoLoadSeq) return;
      setState(() {
        _loadingRepos = false;
        _reposError = describeError(
          err,
          fallback: 'Não foi possível listar repositórios desta conexão.',
        );
      });
    }
  }

  bool get _selectedRepoIsPublic => _repositories.any(
    (repo) =>
        !repo.isPrivate &&
        repo.fullName.toLowerCase() == _repository.toLowerCase(),
  );

  /// O termo vale para um repositório neste servidor: trocar um dos dois
  /// exige aceitar e conferir de novo.
  void _forgetDecision() {
    _readinessSeq++;
    _checkingReadiness = false;
    _readiness = null;
    _acknowledgePublic = false;
  }

  void _changeRepository(String repository, List<AgentView> agents) {
    if (repository.toLowerCase() != _repository.toLowerCase()) {
      _forgetDecision();
    }
    _repository = repository;
    _syncSuggestedName(agents);
  }

  int _effectiveDesiredRunners(RunnerHostView host) {
    final hostMax = host.maxRunners > 0 ? host.maxRunners : 1;
    return _desiredRunners.clamp(1, hostMax);
  }

  void _selectAgent(AgentView agent, CiRunnersState runnersState) {
    setState(() {
      if (_agentId != agent.id) _forgetDecision();
      _agentId = agent.id;
      _archLabelSeeded = false;
      _customLabels.clear();
      _seedDefaultsForAgent(agent, runnersState);
      if (_runtime == 'native' && _selectedRepoIsPublic) {
        _repository = '';
        _repoSearchCtrl.clear();
        _showRepoPicker = true;
      }
      _syncSuggestedName(ref.read(agentsProvider).agents);
    });
  }

  RunnerPoolInput? _buildInput() {
    final agentId = _agentId;
    final connectionId = _connectionId;
    final repo = normalizeGithubRepository(_repository);
    if (agentId == null || connectionId == null || repo.isEmpty) {
      return null;
    }
    final agents = ref.read(agentsProvider).agents;
    final runnersState = ref.read(ciRunnersProvider);
    final host = _currentHostLimits(runnersState, agents);
    final cpus = parseUserDecimal(_cpusCtrl.text);
    final name = _nameCtrl.text.trim().isNotEmpty
        ? _nameCtrl.text.trim()
        : suggestRunnerPoolName(
            repo,
            _selectedAgent(agents)?.name ?? 'servidor',
          );
    final isPublic = _isPublicRepo;

    return RunnerPoolInput(
      name: name,
      agentId: agentId,
      connectionId: connectionId,
      scope: 'repository',
      repository: repo,
      labels: List<String>.unmodifiable(_customLabels),
      desiredRunners: _effectiveDesiredRunners(host),
      cpus: cpus,
      memory: _memoryCtrl.text.trim(),
      toolCache: isPublic ? false : _toolCache,
      acknowledgePublic: (_runtime == 'native' || !isPublic)
          ? false
          : _acknowledgePublic,
      runtime: _runtime,
      scalingMode: _scalingMode,
    );
  }

  Future<void> _runReadiness() async {
    final input = _buildInput();
    if (input == null) return;
    final seq = ++_readinessSeq;
    setState(() {
      _checkingReadiness = true;
      _error = null;
    });
    try {
      final view = await ref
          .read(ciRunnersProvider.notifier)
          .checkReadiness(input);
      if (!mounted || seq != _readinessSeq) return;
      setState(() {
        _readiness = view;
        _checkingReadiness = false;
        if (view.repositoryPublic) {
          _toolCache = false;
        }
      });
    } catch (err) {
      if (!mounted || seq != _readinessSeq) return;
      setState(() {
        _checkingReadiness = false;
        _error = describeError(
          err,
          fallback: 'Erro ao conferir a prontidão do pool.',
        );
      });
    }
  }

  Future<void> _enableForkApproval() async {
    final connectionId = _connectionId;
    final repo = normalizeGithubRepository(_repository);
    if (connectionId == null || repo.isEmpty) return;
    setState(() {
      _busyActionKey = 'fork_approval';
      _error = null;
    });
    try {
      await ref
          .read(ciRunnersProvider.notifier)
          .enableForkApproval(connectionId: connectionId, repository: repo);
      if (!mounted) return;
      setState(() => _busyActionKey = null);
      await _runReadiness();
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _busyActionKey = null;
        _error = describeError(
          err,
          fallback: 'Não foi possível atualizar a política de PR de fork.',
        );
      });
    }
  }

  Future<void> _refreshConnection() async {
    final connectionId = _connectionId;
    if (connectionId == null) return;
    setState(() {
      _busyActionKey = 'connection_permission';
      _error = null;
    });
    try {
      await ref.read(deploysProvider.notifier).refreshGithub(connectionId);
      if (!mounted) return;
      setState(() => _busyActionKey = null);
      await _runReadiness();
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _busyActionKey = null;
        _error = describeError(
          err,
          fallback: 'Erro ao atualizar as permissões da conexão GitHub.',
        );
      });
    }
  }

  Future<void> _createPool() async {
    final input = _buildInput();
    if (input == null) return;
    setState(() {
      _creating = true;
      _error = null;
    });
    try {
      final created = await ref
          .read(ciRunnersProvider.notifier)
          .createPool(input);
      if (!mounted) return;
      setState(() {
        _creating = false;
        _createdPool = created;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _creating = false;
        _error = describeError(
          err,
          fallback: 'Não foi possível criar o pool de runners.',
        );
      });
    }
  }

  FormFieldValidator<String> _cpuValidator(RunnerHostView host) {
    return FormValidators.positiveDecimal(
      max: host.cpus ?? 1024,
      maxMessage: host.cpus != null
          ? 'Não pode ultrapassar o teto do servidor (${formatDecimal(host.cpus, maxDigits: 2)} vCPU).'
          : null,
    );
  }

  FormFieldValidator<String> _memoryValidator(RunnerHostView host) {
    return FormValidators.dockerMemory(
      maxBytes: FormValidators.parseDockerMemoryBytes(host.memory),
      maxMessage: host.memory != null
          ? 'Não pode ultrapassar o teto do servidor (${host.memory}).'
          : null,
    );
  }

  bool _canAdvanceFrom(
    int step,
    CiRunnersState runnersState,
    List<AgentView> agents,
  ) {
    if (step == 0) {
      final selected = _selectedAgent(agents);
      return selected != null && _isAgentEligible(selected, runnersState);
    }
    if (step == 1) {
      if (_runtime == 'native' && _selectedRepoIsPublic) {
        return false;
      }
      return _connectionId != null &&
          normalizeGithubRepository(_repository).contains('/');
    }
    if (step == 2) {
      final host = _currentHostLimits(runnersState, agents);
      final effectiveDesired = _effectiveDesiredRunners(host);
      return _nameCtrl.text.trim().isNotEmpty &&
          host.maxRunners > 0 &&
          effectiveDesired >= 1 &&
          effectiveDesired <= host.maxRunners &&
          _cpuValidator(host)(_cpusCtrl.text) == null &&
          _memoryValidator(host)(_memoryCtrl.text) == null;
    }
    return false;
  }

  bool get _isPublicRepo =>
      (_readiness?.repositoryPublic ?? false) || _selectedRepoIsPublic;

  bool get _canSubmit {
    final readiness = _readiness;
    if (_checkingReadiness || _creating || readiness == null) return false;
    if (!readiness.canCreate || readiness.hasErrors) return false;
    if (_runtime == 'native' && _isPublicRepo) return false;
    if (_isPublicRepo && !_acknowledgePublic) return false;
    return _buildInput() != null;
  }

  void _goNext(List<AgentView> agents) {
    setState(() {
      _error = null;
      if (_step == 1) {
        _syncSuggestedName(agents);
      }
      _step = (_step + 1).clamp(0, 3);
    });
    if (_step == 3) {
      _runReadiness();
    }
  }

  @override
  Widget build(BuildContext context) {
    final agentsState = ref.watch(agentsProvider);
    final deploys = ref.watch(deploysProvider);
    final runnersState = ref.watch(ciRunnersProvider);
    final candidateAgents = agentsState.agents
        .where(
          (a) =>
              a.host.docker.available ||
              a.host.isWindows ||
              a.host.policy.contains('runner_native'),
        )
        .toList(growable: false);
    final eligibleAgents = candidateAgents
        .where((a) => _isAgentEligible(a, runnersState))
        .toList(growable: false);
    final ineligibleAgents = candidateAgents
        .where((a) => !_isAgentEligible(a, runnersState))
        .toList(growable: false);
    final selectedAgent = _selectedAgent(agentsState.agents);
    final connections = deploys.githubConnections;
    final selectedConnection = _connectionById(connections, _connectionId);
    final currentHost = _currentHostLimits(runnersState, agentsState.agents);

    final createdPool = _createdPool;
    if (createdPool != null) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          NestedPanel(
            tone: SemanticTone.success,
            padding: const EdgeInsets.all(12),
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                const Icon(Icons.check_circle_outline, size: 20),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    'Pool "${createdPool.name}" criado! Use '
                    '${createdPool.workflowSnippet} nos seus workflows '
                    '${createdPool.isNative ? 'Windows' : 'Linux'} e confira '
                    'o diagnóstico abaixo (ou conclua para acompanhar depois '
                    'pelo card do pool).',
                    style: context.textTheme.bodySmall?.copyWith(
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(height: 14),
          RunnerDiagnosticsPanel(pool: createdPool),
          const SizedBox(height: 18),
          Align(
            alignment: Alignment.centerRight,
            child: FilledButton.icon(
              onPressed: () => Navigator.of(context).pop(createdPool),
              icon: const Icon(Icons.check, size: 18),
              label: const Text('Concluir'),
            ),
          ),
        ],
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Wrap(
          spacing: 6,
          runSpacing: 6,
          children: <Widget>[
            for (var i = 0; i < _stepTitles.length; i++)
              SemanticChip(
                compact: true,
                label: '${i + 1}. ${_stepTitles[i]}',
                tone: i == _step
                    ? SemanticTone.primary
                    : (i < _step
                          ? SemanticTone.success
                          : SemanticTone.secondary),
                icon: i < _step ? Icons.check_circle_outline : null,
              ),
          ],
        ),
        const SizedBox(height: 16),
        if (_step == 0)
          RunnerPoolWizardServerStep(
            loading: agentsState.loading && candidateAgents.isEmpty,
            loadError: agentsState.error,
            eligible: eligibleAgents,
            ineligible: ineligibleAgents,
            selectedAgentId: _agentId,
            runnersState: runnersState,
            runtimeForAgent: _runtimeForAgent,
            onRetryLoad: ref.read(agentsProvider.notifier).fetchAgents,
            onSelectAgent: (agent) => _selectAgent(agent, runnersState),
          )
        else if (_step == 1)
          _buildStepRepository(
            context,
            connections: connections,
            selectedConnection: selectedConnection,
            agents: agentsState.agents,
          )
        else if (_step == 2)
          RunnerPoolWizardCapacityStep(
            host: currentHost,
            isNative: _runtime == 'native',
            isPublic: _isPublicRepo,
            scalingMode: _scalingMode,
            desiredRunners: _effectiveDesiredRunners(currentHost),
            customLabels: List<String>.unmodifiable(_customLabels),
            toolCache: _toolCache,
            nameController: _nameCtrl,
            cpusController: _cpusCtrl,
            memoryController: _memoryCtrl,
            cpuValidator: _cpuValidator(currentHost),
            memoryValidator: _memoryValidator(currentHost),
            onAdjustHostLimits: _agentId == null
                ? null
                : () async {
                    final updated = await showRunnerHostLimitsSheet(
                      context,
                      host: currentHost,
                    );
                    if (updated != null && mounted) {
                      setState(() {
                        if (updated.maxRunners > 0 &&
                            _desiredRunners > updated.maxRunners) {
                          _desiredRunners = updated.maxRunners;
                        }
                        if (!_resourcesEditedManually) {
                          _applyResourceDefaultsForHost(
                            updated.agentId,
                            ref.read(ciRunnersProvider),
                          );
                        }
                      });
                    }
                  },
            onScalingModeChanged: (mode) => setState(() => _scalingMode = mode),
            onNameChanged: (_) => setState(() => _nameEditedManually = true),
            onLabelsChanged: (nextLabels) => setState(() {
              _customLabels
                ..clear()
                ..addAll(nextLabels);
            }),
            onDesiredChanged: (nextDesired) =>
                setState(() => _desiredRunners = nextDesired),
            onResourcesChanged: () =>
                setState(() => _resourcesEditedManually = true),
            onToolCacheChanged: (value) => setState(() => _toolCache = value),
          )
        else
          _buildStepReadiness(context, selectedAgent: selectedAgent),
        if (_error != null) ...<Widget>[
          const SizedBox(height: 12),
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
        ],
        const SizedBox(height: 18),
        Wrap(
          alignment: WrapAlignment.spaceBetween,
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            if (_step > 0)
              OutlinedButton.icon(
                onPressed: _creating
                    ? null
                    : () => setState(() {
                        _error = null;
                        _step--;
                      }),
                icon: const Icon(Icons.arrow_back, size: 16),
                label: const Text('Voltar'),
              )
            else
              const SizedBox.shrink(),
            if (_step < 3)
              FilledButton.icon(
                onPressed:
                    _canAdvanceFrom(_step, runnersState, agentsState.agents)
                    ? () => _goNext(agentsState.agents)
                    : null,
                icon: const Icon(Icons.arrow_forward, size: 16),
                label: const Text('Continuar'),
              )
            else
              FilledButton.icon(
                onPressed: _canSubmit ? _createPool : null,
                icon: _creating
                    ? const SizedBox(
                        width: 16,
                        height: 16,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.rocket_launch_outlined, size: 18),
                label: Text(_creating ? 'Criando pool…' : 'Criar pool'),
              ),
          ],
        ),
      ],
    );
  }

  Widget _buildStepRepository(
    BuildContext context, {
    required List<DeployGithubConnectionView> connections,
    required DeployGithubConnectionView? selectedConnection,
    required List<AgentView> agents,
  }) {
    final validConnectionIds = connections.map((c) => c.id).toSet();
    final safeConnectionId =
        _connectionId != null && validConnectionIds.contains(_connectionId)
        ? _connectionId
        : null;

    final isNative = _runtime == 'native';
    final warningColors = context.semanticColors.resolve(
      SemanticTone.warning,
      context.colorScheme,
    );

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (isNative) ...<Widget>[
          NestedPanel(
            tone: SemanticTone.warning,
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Icon(
                  Icons.lock_outline,
                  size: 18,
                  color: warningColors.foreground,
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    'Runners nativos no Windows aceitam apenas repositórios '
                    'privados. Como os jobs rodam direto no sistema operacional '
                    'sem isolamento de container, repositórios públicos ficam '
                    'bloqueados.',
                    style: context.textTheme.bodySmall?.copyWith(
                      fontWeight: FontWeight.w600,
                      color: warningColors.onContainer,
                    ),
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(height: 12),
        ],
        if (connections.isEmpty)
          const NestedPanel(
            tone: SemanticTone.warning,
            child: Text(
              'Nenhuma conexão GitHub App encontrada. Conecte o GitHub App primeiro.',
            ),
          )
        else if (connections.length == 1 && selectedConnection != null)
          NestedPanel(
            tone: selectedConnection.canManageRunners
                ? SemanticTone.success
                : SemanticTone.warning,
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
            child: Text(
              'Conexão GitHub: ${selectedConnection.account} (App ${selectedConnection.appSlug})'
              '${selectedConnection.canManageRunners ? '' : ' · falta permissão Administration'}',
              style: context.textTheme.bodySmall?.copyWith(
                fontWeight: FontWeight.w600,
              ),
            ),
          )
        else
          AppDropdownFormField<int>(
            key: ValueKey<int?>(safeConnectionId),
            initialValue: safeConnectionId,
            decoration: const InputDecoration(labelText: 'Conexão GitHub App'),
            items: connections
                .map(
                  (c) => DropdownMenuItem<int>(
                    value: c.id,
                    child: Text(
                      '${c.account} (${c.canManageRunners ? 'com runners' : 'sem Administration'})',
                    ),
                  ),
                )
                .toList(growable: false),
            onChanged: (value) {
              setState(() {
                if (_connectionId != value) {
                  _forgetDecision();
                  _repository = '';
                  _repoSearchCtrl.clear();
                  _showRepoPicker = true;
                }
                _connectionId = value;
                _repositories = const <DeployRepositoryView>[];
              });
              final conn = _connectionById(connections, value);
              if (conn != null && conn.installed) {
                _loadRepositories(conn);
              }
            },
          ),
        const SizedBox(height: 12),
        TextField(
          controller: _repoSearchCtrl,
          decoration: const InputDecoration(
            labelText: 'Repositório (dono/repo)',
            hintText: 'Filtrar ou digitar ex.: maxupunk/monitor-de-rede',
            prefixIcon: Icon(Icons.search),
          ),
          onChanged: (value) {
            setState(() {
              _changeRepository(normalizeGithubRepository(value), agents);
              _showRepoPicker = true;
            });
          },
        ),
        if (isNative && _selectedRepoIsPublic) ...<Widget>[
          const SizedBox(height: 10),
          const NestedPanel(
            tone: SemanticTone.error,
            padding: EdgeInsets.symmetric(horizontal: 12, vertical: 10),
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Icon(Icons.block, size: 18),
                SizedBox(width: 8),
                Expanded(
                  child: Text(
                    'Repositório público bloqueado no modo nativo. Selecione um '
                    'repositório privado para continuar.',
                  ),
                ),
              ],
            ),
          ),
        ],
        if (selectedConnection != null) ...<Widget>[
          const SizedBox(height: 10),
          DeployRepositoryPicker(
            repositories: _repositories,
            query: _repoSearchCtrl.text,
            selectedRepository: _repository,
            loading: _loadingRepos,
            error: _reposError,
            expanded: _showRepoPicker,
            accountLabel: selectedConnection.account,
            connectionInstalled: selectedConnection.installed,
            blockPublicRepositories: isNative,
            onRefresh: () => _loadRepositories(selectedConnection),
            onToggleExpanded: () =>
                setState(() => _showRepoPicker = !_showRepoPicker),
            onSelect: (repo) {
              setState(() {
                _changeRepository(repo.fullName, agents);
                _repoSearchCtrl.text = repo.fullName;
                _showRepoPicker = false;
              });
            },
          ),
        ],
      ],
    );
  }

  Widget _buildStepReadiness(
    BuildContext context, {
    required AgentView? selectedAgent,
  }) {
    final agentName = selectedAgent?.name ?? 'servidor selecionado';
    final isNative = _runtime == 'native';
    final warningColors = context.semanticColors.resolve(
      SemanticTone.warning,
      context.colorScheme,
    );
    final errorColors = context.semanticColors.resolve(
      SemanticTone.error,
      context.colorScheme,
    );

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        RunnerReadinessPanel(
          readiness: _readiness,
          loading: _checkingReadiness,
          busyActionKey: _busyActionKey,
          showWebhookHint: _scalingMode == 'on_demand',
          onRefresh: _runReadiness,
          onEnableForkApproval: _enableForkApproval,
          onRefreshConnection: _refreshConnection,
        ),
        if (_isPublicRepo && isNative) ...<Widget>[
          const SizedBox(height: 10),
          NestedPanel(
            tone: SemanticTone.error,
            padding: const EdgeInsets.all(12),
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Icon(Icons.block, size: 20, color: errorColors.foreground),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    'Repositório público bloqueado no modo nativo: runners '
                    'nativos no Windows aceitam exclusivamente repositórios '
                    'privados (não há termo de aceite para código não '
                    'confiável sem isolamento de container).',
                    style: context.textTheme.bodySmall?.copyWith(
                      fontWeight: FontWeight.w700,
                      color: errorColors.onContainer,
                    ),
                  ),
                ),
              ],
            ),
          ),
        ] else if (_isPublicRepo) ...<Widget>[
          const SizedBox(height: 10),
          NestedPanel(
            tone: SemanticTone.warning,
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
            child: Material(
              type: MaterialType.transparency,
              child: CheckboxListTile(
                contentPadding: EdgeInsets.zero,
                controlAffinity: ListTileControlAffinity.leading,
                value: _acknowledgePublic,
                onChanged: _creating
                    ? null
                    : (value) {
                        setState(() => _acknowledgePublic = value ?? false);
                        // Quem libera a criação é a central, com o termo.
                        _runReadiness();
                      },
                title: Text(
                  'Entendo que workflows deste repositório público vão rodar no '
                  'servidor $agentName.',
                  style: context.textTheme.bodySmall?.copyWith(
                    fontWeight: FontWeight.w700,
                    color: warningColors.onContainer,
                  ),
                ),
                subtitle: Text(
                  'O termo fica registrado em auditoria e os runners só sobem '
                  'enquanto a aprovação de PR de fork estiver ativa.',
                  style: context.textTheme.bodySmall?.copyWith(
                    color: warningColors.onContainer,
                  ),
                ),
              ),
            ),
          ),
        ],
        const SizedBox(height: 12),
        RunnerWorkflowSnippet(
          title: 'Prévia · Como usar no workflow',
          runtime: _runtime,
          recommendedRunsOn: recommendedRunnerRunsOn(
            _customLabels,
            native: isNative,
          ),
          labels: effectiveRunnerLabels(_customLabels, native: isNative),
        ),
      ],
    );
  }
}
