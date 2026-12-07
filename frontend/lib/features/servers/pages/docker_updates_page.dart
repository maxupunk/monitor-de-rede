import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/clipboard_utils.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/docker_models.dart';
import 'package:netmonitor_app/features/servers/models/image_update_models.dart';
import 'package:netmonitor_app/features/servers/providers/docker_provider.dart';
import 'package:netmonitor_app/features/servers/providers/image_updates_provider.dart';
import 'package:netmonitor_app/features/servers/utils/image_update_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/deploy_connections_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/image_updates/docker_update_history_sheet.dart';
import 'package:netmonitor_app/features/servers/widgets/image_updates/image_update_batch_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/image_updates/image_update_policy_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/image_updates/image_update_row.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Aba "Atualizações" do Docker (`/docker/updates` — ADR 030).
///
/// Estado inicial vem uma única vez de `GET /api/docker/updates`; a partir daí
/// tudo chega por SSE (`docker:updates` + `docker:operation`). Zero polling.
class DockerUpdatesPage extends ConsumerStatefulWidget {
  const DockerUpdatesPage({super.key});

  @override
  ConsumerState<DockerUpdatesPage> createState() => _DockerUpdatesPageState();
}

class _DockerUpdatesPageState extends ConsumerState<DockerUpdatesPage> {
  final Set<String> _selectedContainers = <String>{};
  String? _lastHostKey;
  bool _acting = false;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(() async {
      await ref.read(imageUpdatesProvider.notifier).fetchInitialIfNeeded();
      if (!mounted) return;
      final canAdmin =
          ref.read(authProvider).roleIn(ProductArea.servers) == UserRole.admin;
      if (canAdmin && !ref.read(imageUpdatesProvider).policiesLoaded) {
        try {
          await ref.read(imageUpdatesProvider.notifier).fetchPolicies();
        } catch (_) {}
      }
    });
  }

  void _showMessage(String text) {
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(text)));
  }

  Future<void> _checkNow(String hostKey) async {
    if (_acting) return;
    setState(() => _acting = true);
    try {
      await ref.read(imageUpdatesProvider.notifier).checkHost(hostKey);
      _showMessage('Verificação iniciada — o resultado chega ao vivo via SSE.');
    } catch (err) {
      _showMessage(
        describeError(
          err,
          fallback: 'Não foi possível iniciar a verificação de imagens.',
        ),
      );
    } finally {
      if (mounted) setState(() => _acting = false);
    }
  }

  Future<void> _confirmAndApply({
    required String hostKey,
    required String title,
    required List<ImageUpdateContainerView> candidates,
    required ApplyImageUpdatesInput input,
    required bool hostCanUpdate,
    bool clearSelection = false,
  }) async {
    final preview = buildImageUpdateBatchPreview(
      candidates,
      hostCanUpdate: hostCanUpdate,
    );
    final confirmed = await showImageUpdateBatchDialog(
      context,
      title: title,
      preview: preview,
    );
    if (!confirmed || !mounted) return;
    setState(() => _acting = true);
    try {
      final result = await ref
          .read(imageUpdatesProvider.notifier)
          .applyUpdates(hostKey, input);
      if (!mounted) return;
      if (clearSelection) {
        setState(() => _selectedContainers.clear());
      }
      _showMessage(
        result.runs.length == 1
            ? 'Atualização de 1 container enfileirada.'
            : 'Lote com ${result.runs.length} container(s) iniciado.',
      );
    } catch (err) {
      _showMessage(
        describeError(err, fallback: 'Erro ao iniciar atualização de imagens.'),
      );
    } finally {
      if (mounted) setState(() => _acting = false);
    }
  }

  Future<void> _runAction(
    Future<void> Function() action,
    String successMessage,
    String errorFallback,
  ) async {
    if (_acting) return;
    setState(() => _acting = true);
    try {
      await action();
      _showMessage(successMessage);
    } catch (err) {
      _showMessage(describeError(err, fallback: errorFallback));
    } finally {
      if (mounted) setState(() => _acting = false);
    }
  }

  Future<void> _revertContainer(
    String hostKey,
    ImageUpdateContainerView container,
  ) async {
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Voltar ${container.name} à versão anterior?',
      message:
          'O agente reetiquetará a imagem local anterior e recriará o container '
          'sem baixar da internet.',
      confirmLabel: 'Voltar à versão anterior',
      tone: SemanticTone.warning,
    );
    if (!confirmed || !mounted) return;
    setState(() => _acting = true);
    try {
      final history = await ref
          .read(imageUpdatesProvider.notifier)
          .fetchHistory(
            hostKey: hostKey,
            container: container.name,
            perPage: 10,
          );
      final lastSucceeded = history.items
          .where((r) => r.status == 'succeeded')
          .firstOrNull;
      if (!mounted) return;
      if (lastSucceeded == null) {
        _showMessage(
          'Nenhuma atualização anterior concluída encontrada para reverter.',
        );
        return;
      }
      await ref
          .read(imageUpdatesProvider.notifier)
          .revertRun(hostKey, lastSucceeded.id);
      _showMessage('Reversão de ${container.name} iniciada.');
    } catch (err) {
      _showMessage(
        describeError(err, fallback: 'Não foi possível reverter o container.'),
      );
    } finally {
      if (mounted) setState(() => _acting = false);
    }
  }

  ImageUpdatePolicyView? _findPolicy(
    List<ImageUpdatePolicyView> policies, {
    required int agentId,
    required String scope,
    required String target,
  }) {
    for (final p in policies) {
      if (p.agentId == agentId && p.scope == scope && p.target == target) {
        return p;
      }
    }
    return null;
  }

  DockerOperationState? _operationFor(
    List<DockerOperationState> ops,
    ImageUpdateRunView? run,
  ) {
    final opId = run?.operationId;
    if (opId == null || opId.isEmpty) return null;
    for (final op in ops) {
      if (op.operationId == opId) return op;
    }
    return null;
  }

  @override
  Widget build(BuildContext context) {
    final docker = ref.watch(dockerProvider);
    final updatesState = ref.watch(imageUpdatesProvider);
    final auth = ref.watch(authProvider);
    final canAdmin = auth.roleIn(ProductArea.servers) == UserRole.admin;
    final selectedHost = docker.selectedHost;
    final hostKey = docker.selectedHostKey;

    if (_lastHostKey != hostKey) {
      _lastHostKey = hostKey;
      _selectedContainers.clear();
    }

    final hostView = updatesState.hostFor(hostKey);
    final ops = docker.selectedHostOperations;
    final canRead = selectedHost != null && docker.allows('read');
    final hostCanUpdate = hostView?.canUpdate ?? docker.allows('update');

    if (selectedHost == null || !canRead) {
      return EmptyStateView(
        title: 'Nenhum servidor com permissão de leitura',
        description:
            'Conecte um agente com Docker e permissão "read" para verificar '
            'se há imagens pendentes de atualização.',
        icon: Icons.dns_outlined,
        action: FilledButton.icon(
          onPressed: () => context.go('/remote-servers'),
          icon: const Icon(Icons.dns_outlined, size: 18),
          label: const Text('Abrir Servidores remotos'),
        ),
      );
    }

    if (updatesState.loading && !updatesState.loaded && hostView == null) {
      return const LoadingStateView(
        message: 'Carregando verificações de imagens...',
      );
    }

    final containers =
        hostView?.containers ?? const <ImageUpdateContainerView>[];
    final groups = groupImageUpdateContainers(containers);
    final actionableUpdates = containers
        .where((c) => c.hasUpdate && c.actionable)
        .toList(growable: false);
    final rateLimited = containers
        .where((c) => c.status == 'rate_limited')
        .toList(growable: false);
    final agentId =
        hostView?.agentId ?? int.tryParse(hostKey.replaceFirst('agent-', ''));

    final checkedSummary = _formatScheduleSummary(hostView);
    final scheme = context.colorScheme;
    final selectedContainerViews = containers
        .where((c) => _selectedContainers.contains(c.name))
        .toList(growable: false);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Wrap(
          alignment: WrapAlignment.spaceBetween,
          crossAxisAlignment: WrapCrossAlignment.center,
          spacing: 10,
          runSpacing: 8,
          children: <Widget>[
            Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Text(
                  'Atualizações de imagens',
                  style: context.textTheme.titleMedium?.copyWith(
                    fontWeight: FontWeight.w800,
                  ),
                ),
                const SizedBox(height: 2),
                Text(
                  checkedSummary,
                  style: context.textTheme.bodySmall?.copyWith(
                    color: scheme.onSurfaceVariant,
                  ),
                ),
              ],
            ),
            Wrap(
              spacing: 8,
              runSpacing: 8,
              children: <Widget>[
                OutlinedButton.icon(
                  onPressed: () => showDockerUpdateHistorySheet(
                    context,
                    hostKey: hostKey,
                    canAdmin: canAdmin,
                    hostCanUpdate: hostCanUpdate,
                  ),
                  icon: const Icon(Icons.history, size: 17),
                  label: const Text('Histórico'),
                ),
                if (canAdmin && agentId != null)
                  OutlinedButton.icon(
                    onPressed: () => showImageUpdatePolicyDialog(
                      context,
                      agentId: agentId,
                      scope: 'host',
                      target: '',
                      targetLabel: selectedHost.name,
                      existing: _findPolicy(
                        updatesState.policies,
                        agentId: agentId,
                        scope: 'host',
                        target: '',
                      ),
                    ),
                    icon: const Icon(Icons.tune, size: 17),
                    label: const Text('Política do servidor'),
                  ),
                if (canAdmin)
                  FilledButton.tonalIcon(
                    onPressed:
                        _acting ||
                            (hostView?.checking ?? false) ||
                            !selectedHost.online
                        ? null
                        : () => _checkNow(hostKey),
                    icon: (hostView?.checking ?? false)
                        ? const SizedBox(
                            width: 14,
                            height: 14,
                            child: CircularProgressIndicator(strokeWidth: 2),
                          )
                        : const Icon(Icons.refresh, size: 17),
                    label: Text(
                      (hostView?.checking ?? false)
                          ? 'Verificando…'
                          : 'Verificar agora',
                    ),
                  ),
                if (canAdmin && hostCanUpdate && actionableUpdates.isNotEmpty)
                  FilledButton.icon(
                    onPressed: _acting
                        ? null
                        : () => _confirmAndApply(
                            hostKey: hostKey,
                            title:
                                'Atualizar todos (${actionableUpdates.length}) em ${selectedHost.name}',
                            candidates: containers
                                .where((c) => c.hasUpdate)
                                .toList(growable: false),
                            input: const ApplyImageUpdatesInput.all(),
                            hostCanUpdate: hostCanUpdate,
                            clearSelection: true,
                          ),
                    icon: const Icon(Icons.system_update_alt, size: 17),
                    label: Text(
                      'Atualizar todos (${actionableUpdates.length})',
                    ),
                  ),
              ],
            ),
          ],
        ),
        const SizedBox(height: 12),
        if (updatesState.error != null) ...<Widget>[
          NestedPanel(
            tone: SemanticTone.error,
            child: Row(
              children: <Widget>[
                Expanded(child: Text(updatesState.error!)),
                const SizedBox(width: 8),
                TextButton(
                  onPressed: () =>
                      ref.read(imageUpdatesProvider.notifier).fetchInitial(),
                  child: const Text('Tentar novamente'),
                ),
              ],
            ),
          ),
          const SizedBox(height: 10),
        ],
        if (!hostCanUpdate) ...<Widget>[
          _MissingUpdatePermissionBanner(policy: selectedHost.policy),
          const SizedBox(height: 10),
        ],
        if (rateLimited.isNotEmpty) ...<Widget>[
          NestedPanel(
            tone: SemanticTone.warning,
            child: Text(
              rateLimited.first.error != null &&
                      rateLimited.first.error!.trim().isNotEmpty
                  ? rateLimited.first.error!
                  : 'Registry limitou temporariamente as consultas (${rateLimited.length} container(s)). '
                        '${hostView?.nextCheckAt != null ? 'Nova tentativa ${formatRelativeTime(hostView!.nextCheckAt)}.' : ''}',
            ),
          ),
          const SizedBox(height: 10),
        ],
        if (canAdmin &&
            hostCanUpdate &&
            selectedContainerViews.isNotEmpty) ...<Widget>[
          NestedPanel(
            tone: SemanticTone.primary,
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
            child: Wrap(
              alignment: WrapAlignment.spaceBetween,
              crossAxisAlignment: WrapCrossAlignment.center,
              spacing: 10,
              runSpacing: 8,
              children: <Widget>[
                Text(
                  '${selectedContainerViews.length} container(s) selecionado(s)',
                  style: context.textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w700,
                  ),
                ),
                Wrap(
                  spacing: 8,
                  runSpacing: 6,
                  children: <Widget>[
                    TextButton(
                      onPressed: () =>
                          setState(() => _selectedContainers.clear()),
                      child: const Text('Limpar seleção'),
                    ),
                    FilledButton.icon(
                      onPressed: _acting
                          ? null
                          : () => _confirmAndApply(
                              hostKey: hostKey,
                              title:
                                  'Atualizar ${selectedContainerViews.length} selecionado(s)',
                              candidates: selectedContainerViews,
                              input: ApplyImageUpdatesInput.containers(
                                selectedContainerViews
                                    .map((c) => c.name)
                                    .toList(growable: false),
                              ),
                              hostCanUpdate: hostCanUpdate,
                              clearSelection: true,
                            ),
                      icon: const Icon(Icons.system_update_alt, size: 17),
                      label: Text(
                        'Atualizar selecionados (${selectedContainerViews.length})',
                      ),
                    ),
                  ],
                ),
              ],
            ),
          ),
          const SizedBox(height: 10),
        ],
        if (hostView == null ||
            (hostView.checkedAt == null && containers.isEmpty))
          EmptyStateView(
            title: 'Ainda não verificado',
            description:
                'Clique em "Verificar agora" para comparar os digests das imagens '
                'em execução com os registries configurados.',
            icon: Icons.system_update_alt,
            action: canAdmin
                ? FilledButton.icon(
                    onPressed: _acting ? null : () => _checkNow(hostKey),
                    icon: const Icon(Icons.refresh, size: 18),
                    label: const Text('Verificar agora'),
                  )
                : null,
          )
        else ...<Widget>[
          if (hostView.counts.updateAvailable == 0 &&
              hostView.counts.attention == 0 &&
              containers.isNotEmpty) ...<Widget>[
            NestedPanel(
              tone: SemanticTone.success,
              child: Row(
                children: <Widget>[
                  Icon(
                    Icons.check_circle_outline,
                    color: context.semanticColors.success,
                  ),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Text(
                      'Tudo em dia em ${selectedHost.name}: nenhuma imagem com atualização pendente.',
                    ),
                  ),
                ],
              ),
            ),
            const SizedBox(height: 12),
          ],
          for (final group in groups) ...<Widget>[
            SectionCard(
              title: group.label,
              subtitle:
                  '${group.containers.length} container(s) · '
                  '${group.totalUpdatesCount} atualização(ões)',
              icon: group.isComposeProject
                  ? Icons.layers_outlined
                  : Icons.view_in_ar_outlined,
              iconTone: group.totalUpdatesCount > 0
                  ? SemanticTone.warning
                  : SemanticTone.success,
              padding: EdgeInsets.zero,
              trailing: Wrap(
                spacing: 6,
                runSpacing: 6,
                children: <Widget>[
                  if (canAdmin && group.isComposeProject && agentId != null)
                    OutlinedButton.icon(
                      onPressed: () => showImageUpdatePolicyDialog(
                        context,
                        agentId: agentId,
                        scope: 'project',
                        target: group.label,
                        targetLabel: group.label,
                        sampleImage: group.containers.firstOrNull?.image,
                        existing: _findPolicy(
                          updatesState.policies,
                          agentId: agentId,
                          scope: 'project',
                          target: group.label,
                        ),
                      ),
                      icon: const Icon(Icons.tune, size: 15),
                      label: const Text('Política'),
                    ),
                  if (canAdmin &&
                      hostCanUpdate &&
                      group.isComposeProject &&
                      group.actionableUpdatesCount > 0)
                    FilledButton.tonalIcon(
                      onPressed: _acting
                          ? null
                          : () => _confirmAndApply(
                              hostKey: hostKey,
                              title: 'Atualizar projeto ${group.label}',
                              candidates: group.containers,
                              input: ApplyImageUpdatesInput.project(
                                group.label,
                              ),
                              hostCanUpdate: hostCanUpdate,
                            ),
                      icon: const Icon(Icons.system_update_alt, size: 15),
                      label: Text(
                        'Atualizar projeto (${group.actionableUpdatesCount})',
                      ),
                    ),
                ],
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  for (final c in group.containers)
                    ImageUpdateRow(
                      container: c,
                      canAdmin: canAdmin,
                      hostCanUpdate: hostCanUpdate,
                      selected: _selectedContainers.contains(c.name),
                      activeRun: hostView.activeRunFor(c.name),
                      liveOperation: _operationFor(
                        ops,
                        hostView.activeRunFor(c.name),
                      ),
                      busy: _acting,
                      onToggleSelected: (checked) => setState(() {
                        if (checked) {
                          _selectedContainers.add(c.name);
                        } else {
                          _selectedContainers.remove(c.name);
                        }
                      }),
                      onUpdate: () => _confirmAndApply(
                        hostKey: hostKey,
                        title: 'Atualizar ${c.name}',
                        candidates: <ImageUpdateContainerView>[c],
                        input: ApplyImageUpdatesInput.containers(<String>[
                          c.name,
                        ]),
                        hostCanUpdate: hostCanUpdate,
                      ),
                      onOpenPolicy: canAdmin && agentId != null
                          ? () => showImageUpdatePolicyDialog(
                              context,
                              agentId: agentId,
                              scope: 'container',
                              target: c.name,
                              targetLabel: c.name,
                              sampleImage: c.image,
                              existing: _findPolicy(
                                updatesState.policies,
                                agentId: agentId,
                                scope: 'container',
                                target: c.name,
                              ),
                            )
                          : null,
                      onOpenHistory: () => showDockerUpdateHistorySheet(
                        context,
                        hostKey: hostKey,
                        containerName: c.name,
                        canAdmin: canAdmin,
                        hostCanUpdate: hostCanUpdate,
                      ),
                      onRevert: () => _revertContainer(hostKey, c),
                      onOpenCredentials: () =>
                          showDeployConnectionsDialog(context),
                      onOpenDeploys: () => context.go('/deploys'),
                      onApproveRun: hostView.activeRunFor(c.name) != null
                          ? () => _runAction(
                              () => ref
                                  .read(imageUpdatesProvider.notifier)
                                  .approveRun(
                                    hostKey,
                                    hostView.activeRunFor(c.name)!.id,
                                  ),
                              'Atualização de ${c.name} aprovada.',
                              'Erro ao aprovar atualização.',
                            )
                          : null,
                      onRejectRun: hostView.activeRunFor(c.name) != null
                          ? () => _runAction(
                              () => ref
                                  .read(imageUpdatesProvider.notifier)
                                  .rejectRun(
                                    hostKey,
                                    hostView.activeRunFor(c.name)!.id,
                                  ),
                              'Atualização de ${c.name} recusada.',
                              'Erro ao recusar atualização.',
                            )
                          : null,
                      onCancelRun: hostView.activeRunFor(c.name) != null
                          ? () => _runAction(
                              () => ref
                                  .read(imageUpdatesProvider.notifier)
                                  .cancelRun(
                                    hostKey,
                                    hostView.activeRunFor(c.name)!.id,
                                  ),
                              'Atualização de ${c.name} cancelada.',
                              'Erro ao cancelar atualização.',
                            )
                          : null,
                    ),
                ],
              ),
            ),
            const SizedBox(height: 12),
          ],
        ],
      ],
    );
  }

  String _formatScheduleSummary(ImageUpdatesHostView? host) {
    if (host == null || host.checkedAt == null || host.checkedAt!.isEmpty) {
      return 'Ainda não verificado';
    }
    final last = 'Última verificação ${formatRelativeTime(host.checkedAt)}';
    if (host.nextCheckAt != null && host.nextCheckAt!.isNotEmpty) {
      return '$last · próxima ${formatDateTime(host.nextCheckAt)}';
    }
    return last;
  }
}

class _MissingUpdatePermissionBanner extends StatelessWidget {
  const _MissingUpdatePermissionBanner({required this.policy});

  final List<String> policy;

  @override
  Widget build(BuildContext context) {
    final envLine = buildAgentAllowUpdateLine(policy);
    return NestedPanel(
      tone: SemanticTone.warning,
      padding: const EdgeInsets.all(12),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          const Text(
            'Este servidor só verifica. Para atualizar containers, libere '
            '"update" em AGENT_ALLOW no agente:',
          ),
          const SizedBox(height: 8),
          Row(
            children: <Widget>[
              Expanded(
                child: SingleChildScrollView(
                  scrollDirection: Axis.horizontal,
                  child: SelectableText(
                    envLine,
                    style: context.textTheme.bodySmall?.copyWith(
                      fontFamily: 'monospace',
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ),
              ),
              const SizedBox(width: 8),
              TextButton.icon(
                onPressed: () => copyToClipboardWithFeedback(
                  context,
                  envLine,
                  message: 'Linha AGENT_ALLOW copiada.',
                ),
                icon: const Icon(Icons.copy, size: 15),
                label: const Text('Copiar'),
                style: TextButton.styleFrom(
                  visualDensity: VisualDensity.compact,
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }
}
