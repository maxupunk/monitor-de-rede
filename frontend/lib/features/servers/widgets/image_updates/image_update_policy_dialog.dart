import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/config/server_config.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/network_address_utils.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/models/image_update_models.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/providers/image_updates_provider.dart';
import 'package:netmonitor_app/features/servers/utils/image_update_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/deploy_repository_picker.dart';
import 'package:netmonitor_app/features/servers/widgets/image_updates/image_update_workflow_snippet.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Diálogo para configurar política de atualização (host, projeto ou container — §7).
Future<ImageUpdatePolicyView?> showImageUpdatePolicyDialog(
  BuildContext context, {
  required int agentId,
  required String scope,
  required String target,
  required String targetLabel,
  String? sampleImage,
  ImageUpdatePolicyView? existing,
}) {
  return showAdaptiveFormSheet<ImageUpdatePolicyView>(
    context: context,
    title: 'Política de atualização · $targetLabel',
    subtitle:
        'Vale para ${switch (scope) {
          'host' => 'o servidor inteiro',
          'project' => 'o projeto',
          _ => 'o container',
        }} · escolha como o NetMonitor reage a novas imagens',
    maxWidth: 680,
    builder: (_) => ImageUpdatePolicyDialogBody(
      agentId: agentId,
      scope: scope,
      target: target,
      sampleImage: sampleImage,
      existing: existing,
    ),
  );
}

/// Corpo do diálogo de política (exposto para testes de widget).
class ImageUpdatePolicyDialogBody extends ConsumerStatefulWidget {
  const ImageUpdatePolicyDialogBody({
    super.key,
    required this.agentId,
    required this.scope,
    required this.target,
    this.sampleImage,
    this.existing,
  });

  final int agentId;
  final String scope;
  final String target;
  final String? sampleImage;
  final ImageUpdatePolicyView? existing;

  @override
  ConsumerState<ImageUpdatePolicyDialogBody> createState() =>
      _ImageUpdatePolicyDialogBodyState();
}

class _ImageUpdatePolicyDialogBodyState
    extends ConsumerState<ImageUpdatePolicyDialogBody> {
  static const List<
    ({String mode, String title, String subtitle, IconData icon})
  >
  _modes = <({String mode, String title, String subtitle, IconData icon})>[
    (
      mode: 'notify',
      title: 'Notificar',
      subtitle:
          'Confere e avisa quando houver imagem nova. Atualização manual.',
      icon: Icons.notifications_active_outlined,
    ),
    (
      mode: 'auto_ci',
      title: 'Automático pelo CI (GitHub Actions)',
      subtitle:
          'Atualiza quando o workflow do repositório autorizado enviar o hook OIDC.',
      icon: Icons.bolt_outlined,
    ),
    (
      mode: 'auto',
      title: 'Automático agendado',
      subtitle:
          'Atualiza sozinho quando o verificador detectar nova versão (dentro da janela).',
      icon: Icons.schedule_send_outlined,
    ),
    (
      mode: 'off',
      title: 'Desativado',
      subtitle: 'Não consulta o registry nem notifica para este escopo.',
      icon: Icons.block_outlined,
    ),
  ];

  late String _mode;
  late final TextEditingController _repoCtrl;
  late final TextEditingController _refCtrl;
  late final TextEditingController _windowStartCtrl;
  late final TextEditingController _windowEndCtrl;
  int? _credentialId;
  bool _requiresApproval = false;

  List<DeployRepositoryView> _repositories = const <DeployRepositoryView>[];
  bool _loadingRepos = false;
  String? _reposError;
  bool _showRepoPicker = true;

  String? _serverSnippet;
  bool _loadingSnippet = false;
  bool _saving = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    final ex = widget.existing;
    _mode = ex?.mode ?? 'notify';
    _repoCtrl = TextEditingController(text: ex?.githubRepository ?? '');
    _refCtrl = TextEditingController(text: ex?.githubRef ?? '');
    _windowStartCtrl = TextEditingController(text: ex?.windowStart ?? '');
    _windowEndCtrl = TextEditingController(text: ex?.windowEnd ?? '');
    _credentialId = ex?.credentialId;
    _requiresApproval = ex?.requiresApproval ?? false;

    Future<void>.microtask(_bootstrap);
  }

  Future<void> _bootstrap() async {
    final deploys = ref.read(deploysProvider);
    if (deploys.overview == null) {
      await ref.read(deploysProvider.notifier).fetchOverview();
    }
    if (!mounted) return;
    final conns = ref.read(deploysProvider).githubConnections;
    final installed = conns.where((c) => c.installed).firstOrNull;
    if (installed != null) {
      await _loadRepositories(installed);
    }
    if (!mounted) return;
    if (_mode == 'auto_ci' && widget.sampleImage != null) {
      await _loadSnippet();
    }
  }

  Future<void> _loadRepositories(DeployGithubConnectionView conn) async {
    setState(() {
      _loadingRepos = true;
      _reposError = null;
    });
    try {
      final list = await ref
          .read(deploysProvider.notifier)
          .githubRepositories(connectionId: conn.id);
      if (!mounted) return;
      setState(() {
        _repositories = list;
        _loadingRepos = false;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _loadingRepos = false;
        _reposError = describeError(
          err,
          fallback: 'Não foi possível listar repositórios do GitHub.',
        );
      });
    }
  }

  Future<void> _loadSnippet() async {
    final img = widget.sampleImage?.trim() ?? '';
    if (img.isEmpty || _loadingSnippet) return;
    setState(() => _loadingSnippet = true);
    try {
      final snippet = await ref
          .read(imageUpdatesProvider.notifier)
          .fetchWorkflowSnippet(img);
      if (!mounted) return;
      setState(() {
        if (snippet.trim().isNotEmpty) _serverSnippet = snippet;
        _loadingSnippet = false;
      });
    } catch (_) {
      if (mounted) setState(() => _loadingSnippet = false);
    }
  }

  @override
  void dispose() {
    _repoCtrl.dispose();
    _refCtrl.dispose();
    _windowStartCtrl.dispose();
    _windowEndCtrl.dispose();
    super.dispose();
  }

  Future<void> _save() async {
    final normalizedRepo = normalizeGithubRepository(_repoCtrl.text);
    if (_mode == 'auto_ci' &&
        normalizedRepo.isNotEmpty &&
        !normalizedRepo.contains('/')) {
      setState(
        () => _error =
            'Informe o repositório no formato dono/repo (ex.: acme/api).',
      );
      return;
    }

    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      final saved = await ref
          .read(imageUpdatesProvider.notifier)
          .savePolicy(
            widget.existing?.id,
            ImageUpdatePolicyInput(
              agentId: widget.agentId,
              scope: widget.scope,
              target: widget.target,
              mode: _mode,
              githubRepository: _mode == 'auto_ci' ? normalizedRepo : null,
              githubRef: _mode == 'auto_ci' ? _refCtrl.text.trim() : null,
              credentialId: _credentialId,
              windowStart: (_mode == 'auto' || _mode == 'auto_ci')
                  ? _windowStartCtrl.text.trim()
                  : null,
              windowEnd: (_mode == 'auto' || _mode == 'auto_ci')
                  ? _windowEndCtrl.text.trim()
                  : null,
              requiresApproval: (_mode == 'auto' || _mode == 'auto_ci')
                  ? _requiresApproval
                  : false,
            ),
          );
      if (!mounted) return;
      Navigator.of(context).pop(saved);
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _saving = false;
        _error = describeError(err, fallback: 'Erro ao salvar a política.');
      });
    }
  }

  Future<void> _delete() async {
    final existing = widget.existing;
    if (existing == null || _saving) return;
    final ok = await showConfirmActionDialog(
      context: context,
      title: 'Remover política personalizada?',
      message:
          'Este escopo voltará a herdar a política do nível superior ou o padrão global.',
      confirmLabel: 'Remover',
      tone: SemanticTone.warning,
    );
    if (!ok || !mounted) return;
    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      await ref.read(imageUpdatesProvider.notifier).deletePolicy(existing.id);
      if (mounted) Navigator.of(context).pop();
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _saving = false;
        _error = describeError(err, fallback: 'Erro ao remover política.');
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final deploys = ref.watch(deploysProvider);
    final credentials = deploys.credentials;
    final installedConn = deploys.githubConnections
        .where((c) => c.installed)
        .firstOrNull;
    final validCredIds = credentials.map((c) => c.id).toSet();
    final safeCredentialId =
        _credentialId != null && validCredIds.contains(_credentialId)
        ? _credentialId
        : null;

    final centralOrigin = resolveCentralOrigin(
      ref.read(serverConfigProvider).baseUrl,
    );
    final snippet =
        _serverSnippet ??
        buildFallbackImageWorkflowSnippet(
          centralUrl: centralOrigin,
          image: widget.sampleImage ?? '',
        );

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        for (final item in _modes) ...<Widget>[
          ChoiceCard(
            title: item.title,
            subtitle: item.subtitle,
            icon: item.icon,
            selected: _mode == item.mode,
            onTap: () {
              setState(() {
                _mode = item.mode;
                _error = null;
              });
              if (item.mode == 'auto_ci' &&
                  _serverSnippet == null &&
                  widget.sampleImage != null) {
                _loadSnippet();
              }
            },
          ),
          const SizedBox(height: 8),
        ],
        if (_mode == 'auto_ci') ...<Widget>[
          const SizedBox(height: 6),
          TextField(
            controller: _repoCtrl,
            decoration: const InputDecoration(
              labelText: 'Repositório GitHub autorizado (dono/repo)',
              hintText:
                  'Ex.: maxupunk/monitor-de-rede (vazio = só registry interno)',
            ),
            onChanged: (_) => setState(() => _showRepoPicker = true),
          ),
          if (installedConn != null) ...<Widget>[
            const SizedBox(height: 8),
            DeployRepositoryPicker(
              repositories: _repositories,
              query: _repoCtrl.text,
              selectedRepository: normalizeGithubRepository(_repoCtrl.text),
              loading: _loadingRepos,
              error: _reposError,
              expanded: _showRepoPicker,
              accountLabel: installedConn.account,
              connectionInstalled: installedConn.installed,
              onRefresh: () => _loadRepositories(installedConn),
              onToggleExpanded: () =>
                  setState(() => _showRepoPicker = !_showRepoPicker),
              onSelect: (repo) {
                setState(() {
                  _repoCtrl.text = repo.fullName;
                  _showRepoPicker = false;
                });
              },
            ),
          ],
          const SizedBox(height: 10),
          TextField(
            controller: _refCtrl,
            decoration: const InputDecoration(
              labelText: 'Branch ou tag permitida (opcional)',
              hintText: 'Ex.: main ou v* (vazio = qualquer push)',
            ),
          ),
          const SizedBox(height: 12),
          ImageUpdateWorkflowSnippet(
            snippet: snippet,
            loading: _loadingSnippet,
          ),
        ],
        if (_mode == 'auto' || _mode == 'auto_ci') ...<Widget>[
          const SizedBox(height: 12),
          ResponsiveFieldRow(
            breakpoint: 440,
            spacing: 10,
            runSpacing: 10,
            children: <Widget>[
              TextField(
                controller: _windowStartCtrl,
                decoration: const InputDecoration(
                  labelText: 'Início da janela (HH:MM)',
                  hintText: '23:00',
                ),
              ),
              TextField(
                controller: _windowEndCtrl,
                decoration: const InputDecoration(
                  labelText: 'Fim da janela (HH:MM)',
                  hintText: '05:00',
                ),
              ),
            ],
          ),
          const SizedBox(height: 6),
          SwitchListTile(
            contentPadding: EdgeInsets.zero,
            value: _requiresApproval,
            title: const Text('Exigir aprovação de administrador'),
            subtitle: const Text(
              'O run fica em "Aguarda aprovação" antes de recriar o container.',
            ),
            onChanged: (v) => setState(() => _requiresApproval = v),
          ),
        ],
        const SizedBox(height: 10),
        AppDropdownFormField<int?>(
          key: ValueKey<int?>(safeCredentialId),
          initialValue: safeCredentialId,
          decoration: const InputDecoration(
            labelText: 'Credencial do registry (opcional)',
          ),
          items: <DropdownMenuItem<int?>>[
            const DropdownMenuItem<int?>(
              value: null,
              child: Text('Automática (por host do registry)'),
            ),
            ...credentials.map(
              (c) => DropdownMenuItem<int?>(
                value: c.id,
                child: Text('${c.name} (${c.registry ?? 'GitHub'})'),
              ),
            ),
          ],
          onChanged: (v) => setState(() => _credentialId = v),
        ),
        if (_error != null) ...<Widget>[
          const SizedBox(height: 10),
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
        ],
        const SizedBox(height: 16),
        Wrap(
          alignment: WrapAlignment.spaceBetween,
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            if (widget.existing != null)
              OutlinedButton.icon(
                onPressed: _saving ? null : _delete,
                icon: Icon(
                  Icons.delete_outline,
                  size: 18,
                  color: context.colorScheme.error,
                ),
                label: Text(
                  'Remover política',
                  style: TextStyle(color: context.colorScheme.error),
                ),
              )
            else
              const SizedBox.shrink(),
            FilledButton.icon(
              onPressed: _saving ? null : _save,
              icon: const Icon(Icons.save_outlined, size: 18),
              label: Text(_saving ? 'Salvando…' : 'Salvar política'),
            ),
          ],
        ),
      ],
    );
  }
}
