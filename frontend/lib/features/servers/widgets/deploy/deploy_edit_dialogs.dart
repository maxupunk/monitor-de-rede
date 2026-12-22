import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/providers/databases_provider.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/deploy_application_fields.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/deploy_placement_readiness.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/deploy_repository_picker.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/deploy_target_fields.dart';
import 'package:netmonitor_app/features/servers/widgets/docker_history_widgets.dart';
import 'package:netmonitor_app/features/servers/widgets/inline_error_panel.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Edita um alvo de deploy já cadastrado (inclusive reativar).
Future<void> showDeployTargetEditDialog(
  BuildContext context, {
  required DeployApplicationView application,
  required DeployTargetView target,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Editar alvo · ${target.name}',
    subtitle: application.name,
    maxWidth: 720,
    builder: (_) =>
        _DeployTargetEditBody(application: application, target: target),
  );
}

class _DeployTargetEditBody extends ConsumerStatefulWidget {
  const _DeployTargetEditBody({
    required this.application,
    required this.target,
  });

  final DeployApplicationView application;
  final DeployTargetView target;

  @override
  ConsumerState<_DeployTargetEditBody> createState() =>
      _DeployTargetEditBodyState();
}

class _DeployTargetEditBodyState extends ConsumerState<_DeployTargetEditBody>
    with DeployPlacementReadiness<_DeployTargetEditBody> {
  late final DeployTargetDraft _draft = DeployTargetDraft.of(widget.target);
  bool _saving = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(() {
      if (!mounted) return;
      ref.read(deploysProvider.notifier).fetchAgents();
      ref.read(databasesProvider.notifier).fetchConnections();
      _check();
    });
  }

  @override
  void dispose() {
    _draft.dispose();
    super.dispose();
  }

  bool get _placementChanged =>
      _draft.probeId != widget.target.agent?.id ||
      _draft.project.text.trim() != widget.target.project;

  void _check() => checkReadiness(
    probeId: _draft.probeId,
    project: _draft.project.text,
    targetId: _placementChanged ? null : widget.target.id,
  );

  Future<void> _save() async {
    final probeId = _draft.probeId;
    final missing = _draft.name.text.trim().isEmpty
        ? 'Informe o nome do alvo.'
        : probeId == null
        ? 'O servidor deste alvo foi removido: escolha outro.'
        : _draft.project.text.trim().isEmpty
        ? 'Informe o projeto Docker Compose.'
        : _draft.reference.text.trim().isEmpty
        ? 'Informe a branch ou tag.'
        : null;
    if (missing != null || probeId == null) {
      setState(() => _error = missing);
      return;
    }
    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      await ref
          .read(deploysProvider.notifier)
          .saveTarget(
            widget.application.id,
            widget.target.id,
            _draft.toInput(probeId: probeId),
          );
      if (mounted) Navigator.of(context).pop();
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _saving = false;
        _error = describeError(
          err,
          fallback: 'Não foi possível salvar o alvo.',
        );
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final deploys = ref.watch(deploysProvider);
    final current = widget.target.agent;
    final agents = <DeployAgentView>[
      if (current != null && !deploys.agents.any((a) => a.id == current.id))
        current,
      ...deploys.agents,
    ];

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        SwitchListTile(
          contentPadding: EdgeInsets.zero,
          value: _draft.enabled,
          title: const Text('Alvo ativo'),
          subtitle: const Text(
            'Desativado, ele não recebe deploys. Os containers continuam no ar.',
          ),
          onChanged: (value) => setState(() => _draft.enabled = value),
        ),
        const SizedBox(height: 8),
        if (deploys.agentsError != null) ...<Widget>[
          InlineErrorPanel(
            message: deploys.agentsError!,
            onRetry: ref.read(deploysProvider.notifier).fetchAgents,
          ),
          const SizedBox(height: 10),
        ],
        DeployTargetFields(
          draft: _draft,
          agents: agents,
          databases: ref.watch(databasesProvider).connections,
          showVulnerabilityPolicy: widget.application.builder == 'netmonitor',
          currentBackupName: widget.target.backupConnectionName,
          onChanged: () => setState(() => _error = null),
          onPlacementChanged: clearReadiness,
          onProjectSubmitted: _check,
        ),
        if (_placementChanged) ...<Widget>[
          const SizedBox(height: 10),
          const NestedPanel(
            tone: SemanticTone.warning,
            child: Text(
              'Trocar o servidor ou o projeto vale para os próximos deploys. '
              'Os containers do lugar antigo continuam no ar: pare-os você '
              'mesmo depois de publicar no novo.',
            ),
          ),
        ],
        buildReadiness(onRetry: _check),
        _SaveBar(error: _error, saving: _saving, onSave: _save),
      ],
    );
  }
}

/// Edita a aplicação: repositório, arquivos compose, quem compila e a ordem
/// dos alvos.
Future<void> showDeployApplicationEditDialog(
  BuildContext context, {
  required DeployApplicationView application,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Editar aplicação · ${application.name}',
    subtitle: 'Vale a partir do próximo deploy',
    maxWidth: 720,
    builder: (_) => _DeployApplicationEditBody(application: application),
  );
}

class _DeployApplicationEditBody extends ConsumerStatefulWidget {
  const _DeployApplicationEditBody({required this.application});

  final DeployApplicationView application;

  @override
  ConsumerState<_DeployApplicationEditBody> createState() =>
      _DeployApplicationEditBodyState();
}

class _DeployApplicationEditBodyState
    extends ConsumerState<_DeployApplicationEditBody> {
  late final TextEditingController _nameCtrl;
  late final TextEditingController _repoCtrl;
  late final TextEditingController _composeCtrl;
  late final TextEditingController _tagVarCtrl;
  late String _builder;
  late String _rollout;
  late int? _connectionId;
  late int? _buildProbeId;

  /// As imagens a compilar e o repositório de onde elas vieram.
  late List<DeployBuildImage> _images;
  late String _imagesRepository;
  bool _detecting = false;
  int _detectSeq = 0;
  String? _detected;
  bool _saving = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    final app = widget.application;
    _nameCtrl = TextEditingController(text: app.name);
    _repoCtrl = TextEditingController(text: app.repository);
    _composeCtrl = TextEditingController(text: app.composeFiles.join(', '));
    _tagVarCtrl = TextEditingController(text: app.imageTagVariable);
    _builder = app.builder;
    _rollout = app.rollout;
    _connectionId = app.githubConnectionId;
    _buildProbeId = app.buildProbeId;
    _images = app.images;
    _imagesRepository = app.repository;
    Future<void>.microtask(() {
      if (mounted) ref.read(deploysProvider.notifier).fetchAgents();
    });
  }

  @override
  void dispose() {
    _nameCtrl.dispose();
    _repoCtrl.dispose();
    _composeCtrl.dispose();
    _tagVarCtrl.dispose();
    super.dispose();
  }

  String get _repository => normalizeGithubRepository(_repoCtrl.text);

  /// Compilar aqui exige a lista de imagens deste repositório.
  bool get _needsDetection =>
      _builder == 'netmonitor' &&
      (_images.isEmpty || _imagesRepository != _repository);

  void _sourceChanged() {
    _detectSeq++;
    setState(() {
      _detecting = false;
      _detected = null;
      _error = null;
    });
  }

  Future<void> _detect() async {
    final repository = _repository;
    if (repository.isEmpty) return;
    final seq = ++_detectSeq;
    setState(() {
      _detecting = true;
      _detected = null;
      _error = null;
    });
    try {
      final reference = widget.application.targets.firstOrNull?.reference;
      final found = await ref
          .read(deploysProvider.notifier)
          .githubCompose(
            repository: repository,
            // Padrão de tag (`v*`) não é uma ref: vale a branch padrão.
            reference:
                repository != widget.application.repository ||
                    reference == null ||
                    reference.contains('*')
                ? null
                : reference,
            connectionId: _connectionId,
            credentialId: widget.application.credentialId,
          );
      if (!mounted || seq != _detectSeq) return;
      setState(() {
        _detecting = false;
        if (found.images.isNotEmpty || repository != _imagesRepository) {
          _images = found.images;
          _imagesRepository = repository;
        }
        _detected = found.images.isEmpty
            ? 'Nenhuma imagem com build: encontrada no compose. Para o '
                  'NetMonitor compilar, um serviço precisa de build: e image:.'
            : 'Encontrado: ${found.images.map((image) => image.name).join(', ')}'
                  '${found.suggestedFiles.isEmpty ? '' : ' em ${found.suggestedFiles.join(', ')}'}. '
                  'Confira se os arquivos compose abaixo são esses.';
      });
    } catch (err) {
      if (!mounted || seq != _detectSeq) return;
      setState(() {
        _detecting = false;
        _error = describeError(
          err,
          fallback: 'Não foi possível ler o repositório.',
        );
      });
    }
  }

  Future<void> _save() async {
    final missing = _nameCtrl.text.trim().isEmpty
        ? 'Informe o nome da aplicação.'
        : !_repository.contains('/')
        ? 'Informe o repositório como dono/repo.'
        : _needsDetection
        ? 'Toque em "Detectar imagens" antes de salvar: o NetMonitor precisa '
              'saber o que compilar neste repositório.'
        : null;
    if (missing != null) {
      setState(() => _error = missing);
      return;
    }
    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      await ref
          .read(deploysProvider.notifier)
          .saveApplication(
            widget.application.id,
            DeployApplicationInput.edited(
              widget.application,
              name: _nameCtrl.text.trim(),
              repository: _repository,
              githubConnectionId: _connectionId,
              composeFiles: parseComposeFiles(_composeCtrl.text),
              imageTagVariable: _tagVarCtrl.text.trim(),
              images: _imagesRepository == _repository
                  ? _images
                  : const <DeployBuildImage>[],
              rollout: _rollout,
              builder: _builder,
              buildProbeId: _buildProbeId,
            ),
          );
      if (mounted) Navigator.of(context).pop();
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _saving = false;
        _error = describeError(
          err,
          fallback: 'Não foi possível salvar a aplicação.',
        );
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final deploys = ref.watch(deploysProvider);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        TextField(
          controller: _nameCtrl,
          decoration: const InputDecoration(labelText: 'Nome da aplicação'),
        ),
        const SizedBox(height: 12),
        DeployBuilderChoice(
          builder: _builder,
          onChanged: (value) => setState(() {
            _builder = value;
            _error = null;
          }),
        ),
        const SizedBox(height: 12),
        if (deploys.githubConnections.isNotEmpty) ...<Widget>[
          DeployGithubConnectionField(
            connections: deploys.githubConnections,
            value: _connectionId,
            onChanged: (value) {
              _connectionId = value;
              _sourceChanged();
            },
          ),
          const SizedBox(height: 10),
        ],
        InlineFieldActionRow(
          field: TextField(
            controller: _repoCtrl,
            onChanged: (_) => _sourceChanged(),
            decoration: const InputDecoration(
              labelText: 'Repositório (dono/repo)',
              hintText: 'minha-org/meu-app',
            ),
          ),
          action: OutlinedButton.icon(
            onPressed: _detecting || _repository.isEmpty ? null : _detect,
            icon: _detecting
                ? const SizedBox.square(
                    dimension: 15,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  )
                : const Icon(Icons.search, size: 16),
            label: const Text('Detectar imagens'),
          ),
        ),
        if (_detected != null) ...<Widget>[
          const SizedBox(height: 8),
          NestedPanel(
            tone: _images.isEmpty ? SemanticTone.warning : SemanticTone.info,
            child: Text(_detected!),
          ),
        ],
        const SizedBox(height: 10),
        TextField(
          controller: _composeCtrl,
          decoration: const InputDecoration(
            labelText: 'Arquivos Compose (separados por vírgula)',
          ),
        ),
        const SizedBox(height: 10),
        TextField(
          controller: _tagVarCtrl,
          decoration: const InputDecoration(
            labelText: 'Variável da tag da imagem',
            hintText: 'IMAGE_TAG',
          ),
        ),
        const SizedBox(height: 10),
        AppDropdownFormField<String>(
          initialValue: _rollout == 'parallel' ? 'parallel' : 'sequential',
          decoration: const InputDecoration(labelText: 'Ordem dos alvos'),
          items: const <DropdownMenuItem<String>>[
            DropdownMenuItem<String>(
              value: 'sequential',
              child: Text('Um alvo por vez', overflow: TextOverflow.ellipsis),
            ),
            DropdownMenuItem<String>(
              value: 'parallel',
              child: Text('Todos juntos', overflow: TextOverflow.ellipsis),
            ),
          ],
          onChanged: (value) {
            if (value != null) setState(() => _rollout = value);
          },
        ),
        if (_builder == 'netmonitor') ...<Widget>[
          const SizedBox(height: 10),
          DeployBuildAgentField(
            agents: deploys.agents,
            value: _buildProbeId,
            automaticLabel: 'O servidor do primeiro alvo',
            onChanged: (value) => setState(() => _buildProbeId = value),
          ),
        ],
        if (deploys.agentsError != null) ...<Widget>[
          const SizedBox(height: 10),
          InlineErrorPanel(
            message: deploys.agentsError!,
            onRetry: ref.read(deploysProvider.notifier).fetchAgents,
          ),
        ],
        _SaveBar(
          error: _error,
          saving: _saving,
          onSave: _detecting ? null : _save,
        ),
      ],
    );
  }
}

class _SaveBar extends StatelessWidget {
  const _SaveBar({
    required this.error,
    required this.saving,
    required this.onSave,
  });

  final String? error;
  final bool saving;
  final VoidCallback? onSave;

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (error != null) ...<Widget>[
          const SizedBox(height: 12),
          NestedPanel(tone: SemanticTone.error, child: Text(error!)),
        ],
        const SizedBox(height: 16),
        Align(
          alignment: Alignment.centerRight,
          child: FilledButton.icon(
            onPressed: saving ? null : onSave,
            icon: const Icon(Icons.save_outlined, size: 18),
            label: Text(saving ? 'Salvando…' : 'Salvar alterações'),
          ),
        ),
      ],
    );
  }
}
