import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/providers/agents_provider.dart';
import 'package:netmonitor_app/features/servers/providers/ci_runners_provider.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_host_limits_card.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_pool_card.dart';
import 'package:netmonitor_app/features/servers/widgets/ci_runners/runner_pool_wizard_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy/deploy_connections_dialog.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';
import 'package:url_launcher/url_launcher.dart';

/// Página de self-hosted runners do GitHub (`/deploys/runners` — ADR 029).
///
/// Atualizações ao vivo chegam pelo SSE (`deploys:runner-pool`). Zero polling.
class CiRunnersPage extends ConsumerStatefulWidget {
  const CiRunnersPage({super.key});

  @override
  ConsumerState<CiRunnersPage> createState() => _CiRunnersPageState();
}

class _CiRunnersPageState extends ConsumerState<CiRunnersPage> {
  bool _refreshingPermission = false;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(_bootstrap);
  }

  Future<void> _bootstrap() async {
    await Future.wait<void>(<Future<void>>[
      ref.read(ciRunnersProvider.notifier).fetchPools(),
      ref.read(deploysProvider.notifier).fetchOverview(),
      ref.read(agentsProvider.notifier).fetchAgents(),
    ]);
  }

  Future<void> _openPermissionsUrl(String rawUrl) async {
    final uri = Uri.tryParse(rawUrl);
    if (uri == null || (uri.scheme != 'https' && uri.scheme != 'http')) {
      return;
    }
    var opened = false;
    try {
      opened = await launchUrl(uri, mode: LaunchMode.externalApplication);
    } catch (_) {
      opened = false;
    }
    if (!opened && mounted) {
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(
          content: Text(
            'Não foi possível abrir a página de permissões do GitHub.',
          ),
        ),
      );
    }
  }

  Future<void> _refreshConnections(
    List<DeployGithubConnectionView> connections,
  ) async {
    if (_refreshingPermission || connections.isEmpty) return;
    setState(() => _refreshingPermission = true);
    try {
      for (final conn in connections) {
        await ref.read(deploysProvider.notifier).refreshGithub(conn.id);
      }
      if (!mounted) return;
      final updated = ref.read(deploysProvider).githubConnections;
      final hasRunnersPerm = updated.any((c) => c.canManageRunners);
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            hasRunnersPerm
                ? 'Permissão Administration confirmada! Você já pode criar pools.'
                : 'A permissão Administration: Read & write ainda não foi '
                      'aceita no GitHub.',
          ),
        ),
      );
    } catch (err) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            describeError(
              err,
              fallback: 'Erro ao conferir permissões do GitHub App.',
            ),
          ),
        ),
      );
    } finally {
      if (mounted) setState(() => _refreshingPermission = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final runnersState = ref.watch(ciRunnersProvider);
    final deploys = ref.watch(deploysProvider);
    final auth = ref.watch(authProvider);
    final canAdmin = auth.roleIn(ProductArea.servers) == UserRole.admin;

    final connections = deploys.githubConnections;
    final installedConnections = connections
        .where((c) => c.installed)
        .toList(growable: false);
    final hasRunnerCapableConnection = installedConnections.any(
      (c) => c.canManageRunners,
    );

    final loadError =
        runnersState.error ?? (deploys.overview == null ? deploys.error : null);

    final isInitialLoading =
        (runnersState.loading && !runnersState.loaded) ||
        (deploys.loading && deploys.overview == null);

    return ListView(
      children: <Widget>[
        _PageHeader(
          canAdmin: canAdmin,
          canCreatePool: canAdmin && hasRunnerCapableConnection,
          loading: runnersState.loading,
          onRefresh: _bootstrap,
          onOpenConnections: () => showDeployConnectionsDialog(context),
          onNewPool: () => showRunnerPoolWizardDialog(context),
        ),
        const SizedBox(height: 16),
        if (loadError != null) ...<Widget>[
          InlineErrorPanel(message: loadError, onRetry: _bootstrap),
          const SizedBox(height: 12),
        ],
        if (isInitialLoading)
          const LoadingStateView(message: 'Carregando runners do GitHub...')
        else ...<Widget>[
          if (runnersState.loaded) ...<Widget>[
            const RunnerHostLimitsCard(),
            const SizedBox(height: 16),
          ],
          if (runnersState.pools.isEmpty &&
              (!runnersState.loaded || deploys.overview == null))
            // Sem as duas respostas não dá para dizer o que falta fazer.
            const SizedBox.shrink()
          else if (runnersState.pools.isEmpty)
            _buildEmptyState(
              context,
              canAdmin: canAdmin,
              connections: connections,
              installedConnections: installedConnections,
              hasRunnerCapableConnection: hasRunnerCapableConnection,
            )
          else
            for (final pool in runnersState.pools) ...<Widget>[
              RunnerPoolCard(pool: pool, canAdmin: canAdmin),
              const SizedBox(height: 14),
            ],
        ],
      ],
    );
  }

  Widget _buildEmptyState(
    BuildContext context, {
    required bool canAdmin,
    required List<DeployGithubConnectionView> connections,
    required List<DeployGithubConnectionView> installedConnections,
    required bool hasRunnerCapableConnection,
  }) {
    // 1. Sem conexão GitHub App instalada
    if (installedConnections.isEmpty) {
      return SectionCard(
        title: 'Conecte o GitHub App primeiro',
        subtitle:
            'A central gera configurações JIT efêmeras usando o GitHub App — '
            'nenhum token pessoal sai do servidor.',
        icon: Icons.link_outlined,
        child: ChoiceCard(
          title: 'Conectar GitHub App',
          subtitle: connections.isEmpty
              ? 'Crie e instale o GitHub App da central nos repositórios que vão usar runners.'
              : 'Conclua a instalação do GitHub App de ${connections.first.account} nos repositórios.',
          icon: Icons.hub_outlined,
          tone: SemanticTone.primary,
          badge: 'Passo 1',
          badgeTone: SemanticTone.info,
          enabled: canAdmin,
          onTap: () => showDeployConnectionsDialog(context),
        ),
      );
    }

    // 2. Conexão sem permissão `canManageRunners` (Administration: write)
    if (!hasRunnerCapableConnection) {
      final firstConn = installedConnections.first;
      final warningColors = context.semanticColors.resolve(
        SemanticTone.warning,
        context.colorScheme,
      );
      final targetUrl = firstConn.permissionsUrl.isNotEmpty
          ? firstConn.permissionsUrl
          : firstConn.settingsUrl;

      return NestedPanel(
        tone: SemanticTone.warning,
        padding: const EdgeInsets.all(16),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: <Widget>[
            Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Icon(
                  Icons.admin_panel_settings_outlined,
                  size: 22,
                  color: warningColors.foreground,
                ),
                const SizedBox(width: 10),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: <Widget>[
                      Text(
                        'Conceder permissão Administration no GitHub',
                        style: context.textTheme.titleMedium?.copyWith(
                          fontWeight: FontWeight.w800,
                          color: warningColors.onContainer,
                        ),
                      ),
                      const SizedBox(height: 6),
                      Text(
                        'A conexão com ${firstConn.account} ainda não tem permissão '
                        'para registrar runners self-hosted. Salvar a permissão no '
                        'app não basta: o GitHub só a aplica à instalação existente '
                        'depois que ela é aceita.',
                        style: context.textTheme.bodySmall?.copyWith(
                          color: warningColors.onContainer,
                        ),
                      ),
                      const SizedBox(height: 8),
                      Text(
                        '1. Em "Abrir permissões no GitHub", marque '
                        '"Administration: Read & write" e salve.\n'
                        '2. Abra github.com/settings/installations (ou, se o app '
                        'estiver numa organização, Organização → Settings → '
                        'GitHub Apps) e clique em "Configure" no app.\n'
                        '3. No aviso do topo, clique em "Review request" e em '
                        '"Accept new permissions". Em organização, quem aceita é '
                        'um dono dela.\n'
                        '4. Confira se o repositório está entre os liberados para o '
                        'app e volte aqui em "Já concedi, conferir".',
                        style: context.textTheme.bodySmall?.copyWith(
                          color: warningColors.onContainer,
                        ),
                      ),
                    ],
                  ),
                ),
              ],
            ),
            const SizedBox(height: 14),
            Wrap(
              spacing: 8,
              runSpacing: 8,
              children: <Widget>[
                if (targetUrl.isNotEmpty)
                  FilledButton.icon(
                    onPressed: canAdmin
                        ? () => _openPermissionsUrl(targetUrl)
                        : null,
                    icon: const Icon(Icons.open_in_new, size: 17),
                    label: const Text('Abrir permissões no GitHub'),
                  ),
                OutlinedButton.icon(
                  onPressed: canAdmin && !_refreshingPermission
                      ? () => _refreshConnections(installedConnections)
                      : null,
                  icon: _refreshingPermission
                      ? const SizedBox(
                          width: 14,
                          height: 14,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        )
                      : const Icon(Icons.refresh, size: 17),
                  label: const Text('Já concedi, conferir'),
                ),
              ],
            ),
          ],
        ),
      );
    }

    // 3. Tudo pronto, mas ainda sem pools criados
    return SectionCard(
      title: 'Crie seu primeiro pool de runners',
      subtitle:
          'Execute workflows Linux em containers efêmeros isolados ou builds '
          'Windows nativos sob demanda (sem Docker) com limpeza automática.',
      icon: Icons.directions_run_outlined,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          const _OnboardingStepTile(
            step: '1',
            title: 'Escolha um servidor Linux (Docker) ou Windows (nativo)',
            description:
                'As permissões runner (Docker) e runner_native (Windows) ficam '
                'fora do padrão em AGENT_ALLOW para manter controle explícito '
                'de quais servidores executam workflows.',
          ),
          const SizedBox(height: 8),
          const _OnboardingStepTile(
            step: '2',
            title: 'Selecione o repositório e o modo de escala',
            description:
                'No modo nativo Windows apenas repositórios privados são '
                'permitidos, e a escala sob demanda compartilha 1 VM entre '
                'vários projetos sem runners ociosos.',
          ),
          const SizedBox(height: 8),
          const _OnboardingStepTile(
            step: '3',
            title: 'Aponte o workflow para o pool',
            description:
                'Copie o snippet runs-on pronto (Linux ou Windows) e acompanhe '
                'fila e jobs em tempo real aqui.',
          ),
          if (canAdmin) ...<Widget>[
            const SizedBox(height: 14),
            Align(
              alignment: Alignment.centerLeft,
              child: FilledButton.icon(
                onPressed: () => showRunnerPoolWizardDialog(context),
                icon: const Icon(Icons.add, size: 18),
                label: const Text('Criar primeiro pool'),
              ),
            ),
          ],
        ],
      ),
    );
  }
}

class _PageHeader extends StatelessWidget {
  const _PageHeader({
    required this.canAdmin,
    required this.canCreatePool,
    required this.loading,
    required this.onRefresh,
    required this.onOpenConnections,
    required this.onNewPool,
  });

  final bool canAdmin;
  final bool canCreatePool;
  final bool loading;
  final VoidCallback onRefresh;
  final VoidCallback onOpenConnections;
  final VoidCallback onNewPool;

  @override
  Widget build(BuildContext context) {
    return Wrap(
      alignment: WrapAlignment.spaceBetween,
      crossAxisAlignment: WrapCrossAlignment.center,
      spacing: 12,
      runSpacing: 10,
      children: <Widget>[
        ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 640),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: <Widget>[
              Text(
                'Runners do GitHub',
                style: context.textTheme.headlineSmall?.copyWith(
                  fontWeight: FontWeight.w800,
                ),
              ),
              const SizedBox(height: 4),
              Text(
                'Jobs do GitHub Actions nos seus servidores, sem gastar minutos do GitHub.',
                style: context.textTheme.bodyMedium?.copyWith(
                  color: context.colorScheme.onSurfaceVariant,
                ),
              ),
            ],
          ),
        ),
        Wrap(
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            IconButton(
              tooltip: 'Atualizar',
              onPressed: loading ? null : onRefresh,
              icon: const Icon(Icons.refresh),
            ),
            if (canAdmin)
              OutlinedButton.icon(
                onPressed: onOpenConnections,
                icon: const Icon(Icons.link_outlined, size: 18),
                label: const Text('Conexões GitHub'),
              ),
            if (canAdmin)
              FilledButton.icon(
                onPressed: canCreatePool ? onNewPool : null,
                icon: const Icon(Icons.add, size: 18),
                label: const Text('Novo pool'),
              ),
          ],
        ),
      ],
    );
  }
}

class _OnboardingStepTile extends StatelessWidget {
  const _OnboardingStepTile({
    required this.step,
    required this.title,
    required this.description,
  });

  final String step;
  final String title;
  final String description;

  @override
  Widget build(BuildContext context) {
    final scheme = context.colorScheme;
    return NestedPanel(
      padding: const EdgeInsets.all(12),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Container(
            width: 26,
            height: 26,
            alignment: Alignment.center,
            decoration: BoxDecoration(
              color: scheme.primaryContainer,
              borderRadius: BorderRadius.circular(8),
            ),
            child: Text(
              step,
              style: context.textTheme.labelMedium?.copyWith(
                fontWeight: FontWeight.w800,
                color: scheme.onPrimaryContainer,
              ),
            ),
          ),
          const SizedBox(width: 10),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Text(
                  title,
                  style: context.textTheme.titleSmall?.copyWith(
                    fontWeight: FontWeight.w700,
                  ),
                ),
                const SizedBox(height: 2),
                Text(
                  description,
                  style: context.textTheme.bodySmall?.copyWith(
                    color: scheme.onSurfaceVariant,
                  ),
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}
