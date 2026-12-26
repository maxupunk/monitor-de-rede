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
import 'package:netmonitor_app/features/servers/widgets/agent_allow_line.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_host_limits_sheet.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_readiness_panel.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_diagnostics_dialog.dart';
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

  late int _step;
  int? _agentId;
  int? _connectionId;

  final TextEditingController _repoSearchCtrl = TextEditingController();
  final TextEditingController _nameCtrl = TextEditingController();
  final TextEditingController _labelCtrl = TextEditingController();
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
    if (host?.cpus != null) {
      final effectiveCpu = math.min(2.0, host!.cpus!);
      _cpusCtrl.text = formatDecimal(effectiveCpu, maxDigits: 2);
    } else {
      _cpusCtrl.text = '2';
    }
    const defaultMemory = '4g';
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
    _labelCtrl.dispose();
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

  RunnerPoolInput? _buildInput() {
    final agentId = _agentId;
    final connectionId = _connectionId;
    final repo = normalizeGithubRepository(_repository);
    if (agentId == null || connectionId == null || repo.isEmpty) {
      return null;
    }
    final cpus = parseUserDecimal(_cpusCtrl.text);
    final name = _nameCtrl.text.trim().isNotEmpty
        ? _nameCtrl.text.trim()
        : suggestRunnerPoolName(
            repo,
            _selectedAgent(ref.read(agentsProvider).agents)?.name ?? 'servidor',
          );
    final isPublic = _isPublicRepo;

    return RunnerPoolInput(
      name: name,
      agentId: agentId,
      connectionId: connectionId,
      scope: 'repository',
      repository: repo,
      labels: List<String>.unmodifiable(_customLabels),
      desiredRunners: _desiredRunners,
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

  void _addLabel() {
    final label = _labelCtrl.text.trim();
    final isNative = _runtime == 'native';
    if (!isValidRunnerLabel(label, native: isNative)) {
      setState(
        () => _error = isNative
            ? 'Rótulo inválido: use letras, números, ".", "_" ou "-" (até 50 caracteres; self-hosted, netmonitor e windows já são aplicados automaticamente).'
            : 'Rótulo inválido: use letras, números, ".", "_" ou "-" (até 50 caracteres, sem self-hosted/netmonitor).',
      );
      return;
    }
    if (_customLabels.length >= 10) {
      setState(() => _error = 'Máximo de 10 rótulos customizados por pool.');
      return;
    }
    if (_customLabels.any((l) => l.toLowerCase() == label.toLowerCase())) {
      _labelCtrl.clear();
      return;
    }
    setState(() {
      _customLabels.add(label);
      _labelCtrl.clear();
      _error = null;
    });
  }

  void _toggleQuickLabel(String label) {
    setState(() {
      _error = null;
      final idx = _customLabels.indexWhere(
        (l) => l.toLowerCase() == label.toLowerCase(),
      );
      if (idx >= 0) {
        _customLabels.removeAt(idx);
      } else if (_customLabels.length < 10) {
        _customLabels.add(label);
      }
    });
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
      return _nameCtrl.text.trim().isNotEmpty &&
          host.maxRunners > 0 &&
          _desiredRunners >= 1 &&
          _desiredRunners <= host.maxRunners &&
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
          _buildStepServer(
            context,
            loading: agentsState.loading && candidateAgents.isEmpty,
            loadError: agentsState.error,
            eligible: eligibleAgents,
            ineligible: ineligibleAgents,
            runnersState: runnersState,
          )
        else if (_step == 1)
          _buildStepRepository(
            context,
            connections: connections,
            selectedConnection: selectedConnection,
            agents: agentsState.agents,
          )
        else if (_step == 2)
          _buildStepCapacity(
            context,
            host: currentHost,
            runnersState: runnersState,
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

  Widget _buildStepServer(
    BuildContext context, {
    required bool loading,
    required String? loadError,
    required List<AgentView> eligible,
    required List<AgentView> ineligible,
    required CiRunnersState runnersState,
  }) {
    if (loading) {
      return const LoadingStateView(message: 'Carregando servidores...');
    }
    if (eligible.isEmpty && ineligible.isEmpty && loadError != null) {
      return InlineErrorPanel(
        message: loadError,
        onRetry: ref.read(agentsProvider.notifier).fetchAgents,
      );
    }
    if (eligible.isEmpty && ineligible.isEmpty) {
      return const NestedPanel(
        tone: SemanticTone.warning,
        child: Text(
          'Nenhum servidor Linux com Docker ou Windows nativo foi encontrado. '
          'Cadastre ou conecte um agente em Servidores remotos.',
        ),
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Text(
          'Escolha em qual servidor os runners vão executar',
          style: context.textTheme.titleSmall?.copyWith(
            fontWeight: FontWeight.w700,
          ),
        ),
        const SizedBox(height: 10),
        for (final agent in eligible) ...<Widget>[
          Builder(
            builder: (context) {
              final runtime = _runtimeForAgent(agent);
              final isNative = runtime == 'native';
              final runtimeMeta = runnerRuntimeMeta(
                runtime,
                hostOs: agent.host.os,
              );
              final hostView = runnersState.hostFor(agent.id);
              final hostTools = hostView?.tools ?? const <RunnerToolStatus>[];
              final subtitleParts = <String>[
                agent.host.arch ?? 'x86_64',
                if (isNative)
                  'Execução nativa (sem Docker) · Permissão runner_native ativa'
                else
                  'Docker ${agent.host.docker.version ?? 'disponível'} · Permissão runner ativa',
              ];
              return Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  ChoiceCard(
                    title: agent.name,
                    subtitle: subtitleParts.join(' · '),
                    icon: runtimeMeta.icon,
                    tone: runtimeMeta.tone,
                    badge: runtimeMeta.label,
                    badgeTone: runtimeMeta.tone,
                    selected: _agentId == agent.id,
                    onTap: () => setState(() {
                      if (_agentId != agent.id) _forgetDecision();
                      _agentId = agent.id;
                      _archLabelSeeded = false;
                      _resourcesEditedManually = false;
                      _customLabels.clear();
                      _seedDefaultsForAgent(agent, runnersState);
                      _syncSuggestedName(ref.read(agentsProvider).agents);
                    }),
                  ),
                  if (hostTools.isNotEmpty) ...<Widget>[
                    const SizedBox(height: 6),
                    Padding(
                      padding: const EdgeInsets.only(left: 4),
                      child: Wrap(
                        spacing: 6,
                        runSpacing: 6,
                        children: hostTools
                            .map((tool) {
                              final displayName = runnerToolDisplayName(
                                tool.name,
                              );
                              final isRequiredMissing =
                                  !tool.available &&
                                  tool.name.trim().toLowerCase() == 'git';
                              return SemanticChip(
                                compact: true,
                                tone: tool.available
                                    ? SemanticTone.success
                                    : (isRequiredMissing
                                          ? SemanticTone.error
                                          : SemanticTone.warning),
                                icon: tool.available
                                    ? runnerToolIcon(tool.name)
                                    : (isRequiredMissing
                                          ? Icons.error_outline
                                          : Icons.warning_amber_outlined),
                                label: tool.available
                                    ? (tool.version != null
                                          ? '$displayName ${tool.version}'
                                          : displayName)
                                    : '$displayName · ausente',
                              );
                            })
                            .toList(growable: false),
                      ),
                    ),
                  ],
                ],
              );
            },
          ),
          const SizedBox(height: 8),
        ],
        if (ineligible.isNotEmpty) ...<Widget>[
          const SizedBox(height: 6),
          Text(
            'Servidores indisponíveis para runners',
            style: context.textTheme.labelLarge?.copyWith(
              fontWeight: FontWeight.w700,
              color: context.colorScheme.onSurfaceVariant,
            ),
          ),
          const SizedBox(height: 8),
          for (final agent in ineligible) ...<Widget>[
            _IneligibleAgentCard(
              agent: agent,
              maxRunners:
                  runnersState.hostFor(agent.id)?.maxRunners ??
                  kDefaultHostMaxRunners,
            ),
            const SizedBox(height: 8),
          ],
        ],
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

  Widget _buildStepCapacity(
    BuildContext context, {
    required RunnerHostView host,
    required CiRunnersState runnersState,
  }) {
    final isPublic = _isPublicRepo;
    final isNative = _runtime == 'native';
    final isOnDemand = _scalingMode == 'on_demand';
    final hostMax = host.maxRunners > 0 ? host.maxRunners : 1;
    final desired = _desiredRunners.clamp(1, hostMax);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        NestedPanel(
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
          child: Wrap(
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            spacing: 8,
            runSpacing: 8,
            children: <Widget>[
              Text(
                'Limite do servidor: ${countNoun(host.maxRunners, 'runner')} · ${formatRunnerHostResourceSummary(host.cpus, host.memory)}',
                style: context.textTheme.bodySmall?.copyWith(
                  fontWeight: FontWeight.w600,
                ),
              ),
              if (_agentId != null)
                OutlinedButton.icon(
                  onPressed: () async {
                    final updated = await showRunnerHostLimitsSheet(
                      context,
                      host: host,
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
                  icon: const Icon(Icons.tune, size: 16),
                  label: const Text('Ajustar limites'),
                ),
            ],
          ),
        ),
        const SizedBox(height: 12),
        Text(
          'Modo de escala',
          style: context.textTheme.titleSmall?.copyWith(
            fontWeight: FontWeight.w700,
          ),
        ),
        const SizedBox(height: 8),
        ChoiceCard(
          title: 'Sob demanda',
          subtitle:
              'Escala a partir de 0 via webhook workflow_job. Uma única VM '
              'Windows atende vários repositórios privados em fila justa sem '
              'runners ociosos.',
          icon: Icons.bolt_outlined,
          tone: SemanticTone.success,
          badge: isNative ? 'Recomendado para Windows' : 'Sob demanda',
          badgeTone: SemanticTone.success,
          selected: isOnDemand,
          onTap: () => setState(() => _scalingMode = 'on_demand'),
        ),
        const SizedBox(height: 8),
        ChoiceCard(
          title: 'Fixo (Sempre pronto)',
          subtitle:
              'Mantém N runners conectados esperando jobs. Ideal se a central '
              'não recebe webhook público do GitHub.',
          icon: Icons.layers_outlined,
          tone: SemanticTone.primary,
          selected: !isOnDemand,
          onTap: () => setState(() => _scalingMode = 'fixed'),
        ),
        const SizedBox(height: 12),
        TextField(
          controller: _nameCtrl,
          decoration: const InputDecoration(
            labelText: 'Nome do pool',
            hintText: 'monitor-de-rede-central',
          ),
          onChanged: (_) => setState(() => _nameEditedManually = true),
        ),
        const SizedBox(height: 12),
        Row(
          children: <Widget>[
            Expanded(
              child: TextField(
                controller: _labelCtrl,
                decoration: InputDecoration(
                  labelText: 'Rótulos customizados',
                  hintText: isNative
                      ? 'Ex.: flutter, x64, msvc'
                      : 'Ex.: linux-x64, rust',
                ),
                onSubmitted: (_) => _addLabel(),
              ),
            ),
            const SizedBox(width: 8),
            OutlinedButton(
              onPressed: _addLabel,
              child: const Text('Adicionar'),
            ),
          ],
        ),
        const SizedBox(height: 8),
        Wrap(
          spacing: 6,
          runSpacing: 6,
          children: <Widget>[
            const SemanticChip(
              label: 'self-hosted',
              tone: SemanticTone.secondary,
              compact: true,
            ),
            const SemanticChip(
              label: 'netmonitor',
              tone: SemanticTone.secondary,
              compact: true,
            ),
            if (isNative)
              const SemanticChip(
                label: 'windows',
                tone: SemanticTone.info,
                icon: Icons.window_outlined,
                compact: true,
              ),
            for (final label in _customLabels)
              InputChip(
                label: Text(label),
                onDeleted: () => setState(() => _customLabels.remove(label)),
              ),
          ],
        ),
        if (isNative) ...<Widget>[
          const SizedBox(height: 8),
          Text(
            'Os rótulos self-hosted, netmonitor e windows já são aplicados automaticamente. Sugestões rápidas:',
            style: context.textTheme.bodySmall?.copyWith(
              color: context.colorScheme.onSurfaceVariant,
            ),
          ),
          const SizedBox(height: 6),
          Wrap(
            spacing: 6,
            runSpacing: 6,
            children: kWindowsQuickRunnerLabels
                .map((quickLabel) {
                  final selected = _customLabels.any(
                    (l) => l.toLowerCase() == quickLabel.toLowerCase(),
                  );
                  return FilterChip(
                    selected: selected,
                    label: Text(quickLabel),
                    onSelected: (_) => _toggleQuickLabel(quickLabel),
                  );
                })
                .toList(growable: false),
          ),
        ],
        const SizedBox(height: 12),
        Row(
          children: <Widget>[
            Flexible(
              child: Text(
                isOnDemand
                    ? 'Máximo de builds simultâneos:'
                    : 'Runners sempre prontos:',
                style: context.textTheme.labelLarge?.copyWith(
                  fontWeight: FontWeight.w700,
                ),
              ),
            ),
            const SizedBox(width: 8),
            IconButton(
              tooltip: 'Diminuir',
              onPressed: desired > 1
                  ? () => setState(() => _desiredRunners = desired - 1)
                  : null,
              icon: const Icon(Icons.remove_circle_outline),
            ),
            Text(
              '$desired',
              style: context.textTheme.titleMedium?.copyWith(
                fontWeight: FontWeight.w800,
              ),
            ),
            IconButton(
              tooltip: 'Aumentar',
              onPressed: desired < hostMax
                  ? () => setState(() => _desiredRunners = desired + 1)
                  : null,
              icon: const Icon(Icons.add_circle_outline),
            ),
          ],
        ),
        if (isOnDemand) ...<Widget>[
          const SizedBox(height: 2),
          Text(
            'Mantém 0 runners ociosos quando não há jobs na fila e limita até '
            '${countNoun(desired, 'build simultâneo', 'builds simultâneos')} deste pool.',
            style: context.textTheme.bodySmall?.copyWith(
              color: context.colorScheme.onSurfaceVariant,
            ),
          ),
        ],
        const SizedBox(height: 10),
        ResponsiveFieldRow(
          breakpoint: 440,
          spacing: 10,
          runSpacing: 10,
          children: <Widget>[
            TextFormField(
              controller: _cpusCtrl,
              autovalidateMode: AutovalidateMode.onUserInteraction,
              keyboardType: const TextInputType.numberWithOptions(
                decimal: true,
              ),
              decoration: const InputDecoration(
                labelText: 'Limite de CPU (vCPUs)',
                hintText: '2',
              ),
              validator: _cpuValidator(host),
              onChanged: (_) => setState(() => _resourcesEditedManually = true),
            ),
            TextFormField(
              controller: _memoryCtrl,
              autovalidateMode: AutovalidateMode.onUserInteraction,
              decoration: const InputDecoration(
                labelText: 'Limite de memória',
                hintText: '4g',
                helperText:
                    'Número inteiro + b, k, m ou g. Ex.: 512m, 4g (1,5 GB = 1536m).',
                helperMaxLines: 2,
              ),
              validator: _memoryValidator(host),
              onChanged: (_) => setState(() => _resourcesEditedManually = true),
            ),
          ],
        ),
        const SizedBox(height: 8),
        SwitchListTile(
          contentPadding: EdgeInsets.zero,
          value: isPublic ? false : _toolCache,
          title: const Text('Ativar cache de ferramentas entre jobs'),
          subtitle: Text(
            isPublic
                ? 'Bloqueado em repositórios públicos para impedir vazamento entre execuções.'
                : (isNative
                      ? 'Preserva PUB_CACHE e RUNNER_TOOL_CACHE entre builds para acelerar Flutter/SDKs; a pasta de trabalho (_work) continua limpa a cada job.'
                      : 'Volume dedicado (/opt/hostedtoolcache) sem acesso ao disco do host.'),
          ),
          onChanged: isPublic
              ? null
              : (value) => setState(() => _toolCache = value),
        ),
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

class _IneligibleAgentCard extends StatelessWidget {
  const _IneligibleAgentCard({required this.agent, required this.maxRunners});

  final AgentView agent;
  final int maxRunners;

  @override
  Widget build(BuildContext context) {
    final isWindows = agent.host.isWindows;
    final requiredPerm = isWindows ? 'runner_native' : 'runner';
    final runtimeMeta = runnerRuntimeMeta(
      isWindows ? 'native' : 'docker',
      hostOs: agent.host.os,
    );
    final missingPermission = !agent.host.policy.contains(requiredPerm);
    final zeroLimit = agent.connected && !missingPermission && maxRunners <= 0;
    final reason = !agent.connected
        ? 'Agente offline no momento.'
        : missingPermission
        ? (isWindows
              ? 'A permissão "runner_native" não está liberada em AGENT_ALLOW '
                    'neste servidor Windows. Acrescente a linha abaixo em '
                    r'C:\ProgramData\NetMonitorAgent\agent.env (ou gere um novo '
                    'código de instalação com Runners nativos marcado) e '
                    'reinicie o serviço NetMonitorAgent.'
              : (agent.local
                    ? 'A permissão "runner" não está liberada para o agente local da '
                          'central. Acrescente-a ao LOCAL_AGENT_ALLOW no .env da central '
                          '(a linha abaixo) e recrie o agente: '
                          'docker compose up -d netmonitor-agent. A política é local '
                          'ao servidor — a central não a amplia sozinha.'
                    : 'A permissão "runner" não está liberada em AGENT_ALLOW neste '
                          'servidor. Acrescente a linha abaixo à configuração do agente e '
                          'reinicie-o.'))
        : zeroLimit
        ? 'Limite de runners zerado neste servidor (0). Ajuste em Limites por servidor.'
        : 'Servidor indisponível para runners.';
    final envLine = isWindows
        ? buildAgentAllowRunnerNativeLine(agent.host.policy, local: agent.local)
        : buildAgentAllowRunnerLine(agent.host.policy, local: agent.local);
    final badgeLabel = !agent.connected
        ? 'Offline'
        : (missingPermission
              ? 'Sem permissão $requiredPerm'
              : 'Limite zerado (0)');

    return NestedPanel(
      tone: SemanticTone.warning,
      padding: const EdgeInsets.all(12),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          Wrap(
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            spacing: 8,
            runSpacing: 6,
            children: <Widget>[
              Row(
                mainAxisSize: MainAxisSize.min,
                children: <Widget>[
                  Icon(runtimeMeta.icon, size: 18),
                  const SizedBox(width: 8),
                  Flexible(
                    child: Text(
                      agent.name,
                      style: context.textTheme.titleSmall?.copyWith(
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                  ),
                ],
              ),
              Wrap(
                spacing: 6,
                runSpacing: 4,
                children: <Widget>[
                  SemanticChip(
                    compact: true,
                    tone: runtimeMeta.tone,
                    icon: runtimeMeta.icon,
                    label: runtimeMeta.label,
                  ),
                  SemanticChip(
                    compact: true,
                    tone: !agent.connected
                        ? SemanticTone.error
                        : SemanticTone.warning,
                    label: badgeLabel,
                  ),
                ],
              ),
            ],
          ),
          const SizedBox(height: 6),
          Text(reason, style: context.textTheme.bodySmall),
          if (missingPermission) ...<Widget>[
            const SizedBox(height: 8),
            AgentAllowLine(line: envLine),
          ],
        ],
      ),
    );
  }
}
