import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/areas/composition_registries.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/file_download.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/models/admin_models.dart';
import 'package:netmonitor_app/features/core/presentation/backup/backup_copies_sheet.dart';
import 'package:netmonitor_app/features/core/presentation/backup/backup_file_restore_card.dart';
import 'package:netmonitor_app/features/core/presentation/backup/backup_plan_sheet.dart';
import 'package:netmonitor_app/features/core/providers/backup_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

export 'package:netmonitor_app/features/core/presentation/backup/backup_file_restore_card.dart';

/// Tela de Backup e Restauração com composição dinâmica via `BackupTabRegistry`
/// (paridade com `BackupPage.vue`: Sistema + abas plugadas por `servers-dev`).
class BackupPage extends ConsumerStatefulWidget {
  const BackupPage({super.key, this.initialTab});

  final String? initialTab;

  @override
  ConsumerState<BackupPage> createState() => _BackupPageState();
}

class _BackupPageState extends ConsumerState<BackupPage>
    with TickerProviderStateMixin {
  TabController? _tabController;
  List<String> _tabIds = const <String>[];

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) ref.read(backupProvider.notifier).fetchPlan();
    });
  }

  int _resolveTabIndex(List<String> tabIds, String? rawTab) {
    if (tabIds.isEmpty || rawTab == null || rawTab.isEmpty) return 0;
    final exact = tabIds.indexOf(rawTab);
    if (exact >= 0) return exact;
    if (rawTab == 'destinos') {
      final storagesIdx = tabIds.indexWhere(
        (id) => id == 'storages' || id == 'destinos',
      );
      if (storagesIdx >= 0) return storagesIdx;
    }
    return 0;
  }

  @override
  void didUpdateWidget(covariant BackupPage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.initialTab != widget.initialTab) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted || _tabController == null || _tabIds.isEmpty) return;
        final target = _resolveTabIndex(_tabIds, widget.initialTab);
        if (target >= 0 &&
            target < _tabController!.length &&
            _tabController!.index != target) {
          _tabController!.animateTo(target);
        }
      });
    }
  }

  @override
  void dispose() {
    _tabController?.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final auth = ref.watch(authProvider);
    if (!auth.isAdmin) {
      return const EmptyStateView(
        title: 'Acesso restrito a administradores',
        description:
            'Backups e restaurações são permitidos apenas para administradores.',
        icon: Icons.lock_outline,
        tone: SemanticTone.error,
      );
    }

    final externalTabs = BackupTabRegistry.resolve(isAdmin: auth.isAdmin);
    final tabs =
        <({String id, String title, IconData icon, WidgetBuilder builder})>[
          (
            id: 'protegido',
            title: 'O que está protegido',
            icon: Icons.shield_outlined,
            builder: (_) => const _SystemBackupTab(),
          ),
          for (final ext in externalTabs)
            (
              id: ext.id,
              title: ext.title,
              icon: ext.icon,
              builder: ext.builder,
            ),
        ];

    final tabIds = tabs.map((t) => t.id).toList(growable: false);
    _tabIds = tabIds;
    final initialIndex = _resolveTabIndex(tabIds, widget.initialTab);
    if (_tabController == null || _tabController!.length != tabs.length) {
      _tabController?.dispose();
      _tabController = TabController(
        length: tabs.length,
        vsync: this,
        initialIndex: initialIndex,
      );
    }
    final tabController = _tabController!;

    return LayoutBuilder(
      builder: (context, constraints) {
        final isCompact = constraints.maxWidth < 680;
        return NestedScrollView(
          headerSliverBuilder: (context, innerBoxIsScrolled) => <Widget>[
            SliverToBoxAdapter(
              child: Padding(
                padding: const EdgeInsets.only(bottom: 8),
                child: SearchFilterHeader(
                  title: 'Backup e Restauração',
                  subtitle: isCompact
                      ? null
                      : 'Cópias agendadas do sistema, exportação completa e destinos de armazenamento',
                ),
              ),
            ),
            AppTabBar.pinned(
              controller: tabController,
              tabs: <AppTabItem>[
                for (final t in tabs) AppTabItem(label: t.title, icon: t.icon),
              ],
            ),
          ],
          body: TabBarView(
            controller: tabController,
            children: <Widget>[for (final t in tabs) t.builder(context)],
          ),
        );
      },
    );
  }
}

class _SystemBackupTab extends ConsumerStatefulWidget {
  const _SystemBackupTab();

  @override
  ConsumerState<_SystemBackupTab> createState() => _SystemBackupTabState();
}

class _SystemBackupTabState extends ConsumerState<_SystemBackupTab> {
  Future<void> _openPlanSheet(SystemBackupPlan plan) {
    return showAdaptiveFormSheet<void>(
      context: context,
      title: 'Plano de backup automático',
      subtitle: 'Onde guardar, de quanto em quanto tempo e quantas cópias.',
      builder: (_) => BackupPlanSheetBody(plan: plan),
    );
  }

  Future<void> _openCopiesSheet(SystemBackupPlan plan, int storageId) {
    return showAdaptiveFormSheet<void>(
      context: context,
      title: 'Restaurar cópia do destino',
      subtitle: plan.storageDestinationName ?? 'Destino configurado',
      maxWidth: 640,
      builder: (_) => BackupCopiesSheetBody(storageId: storageId),
    );
  }

  Future<void> _runNow() async {
    final messenger = ScaffoldMessenger.of(context);
    String message;
    try {
      await ref.read(backupProvider.notifier).runNow();
      message = 'Backup do sistema concluído.';
    } catch (err) {
      message = describeActionError(err);
    }
    messenger.showSnackBar(SnackBar(content: Text(message)));
  }

  Future<void> _cancelRun(SystemBackupRun run) async {
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Cancelar o backup do NetMonitor?',
      message:
          'A cópia em andamento é interrompida e o arquivo incompleto é '
          'apagado. As cópias que já existem continuam guardadas.',
      confirmLabel: 'Cancelar backup',
      cancelLabel: 'Continuar o backup',
      tone: SemanticTone.warning,
    );
    if (!confirmed || !mounted) return;
    final messenger = ScaffoldMessenger.of(context);
    try {
      await ref.read(backupProvider.notifier).cancelRun(run.id);
    } catch (err) {
      messenger.showSnackBar(
        SnackBar(content: Text('Não cancelado: ${describeActionError(err)}')),
      );
    }
  }

  static String _lastRunText(SystemBackupPlan plan) {
    if (plan.lastBackupAt == null) return 'Nunca executado';
    final result = switch (plan.lastBackupStatus) {
      'success' => ' (concluído)',
      'failed' => ' (falhou)',
      'cancelled' => ' (cancelado)',
      _ => '',
    };
    return '${formatDateTime(plan.lastBackupAt)}$result';
  }

  static String _nextRunText(SystemBackupPlan plan) {
    if (plan.storageDestinationId == null) return 'Sem destino configurado';
    if (!plan.backupEnabled) return 'Backup automático desligado';
    final next = DateTime.tryParse(plan.nextBackupAt ?? '');
    if (next == null) return '—';
    // Vencido conta como "agora": o próximo ciclo do servidor o pega.
    return next.isBefore(DateTime.now().add(const Duration(minutes: 1)))
        ? 'Nos próximos minutos'
        : formatDateTime(plan.nextBackupAt);
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(backupProvider);
    final plan = state.plan;
    final running = state.backupRunning;
    final run = state.run;
    final cancelling = running && (run?.cancelling ?? false);
    final storageId = plan?.storageDestinationId;
    final active = plan?.backupEnabled == true && storageId != null;

    return RefreshIndicator(
      onRefresh: () => ref.read(backupProvider.notifier).fetchPlan(),
      child: ListView(
        padding: const EdgeInsets.only(top: 12),
        physics: const AlwaysScrollableScrollPhysics(),
        children: <Widget>[
          if (state.error != null) ...<Widget>[
            NestedPanel(
              tone: SemanticTone.error,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  Text(
                    'Não foi possível carregar o plano de backup: ${state.error}',
                  ),
                  const SizedBox(height: 8),
                  Align(
                    alignment: Alignment.centerRight,
                    child: OutlinedButton.icon(
                      onPressed: () =>
                          ref.read(backupProvider.notifier).fetchPlan(),
                      icon: const Icon(Icons.refresh, size: 16),
                      label: const Text('Tentar novamente'),
                    ),
                  ),
                ],
              ),
            ),
            const SizedBox(height: 12),
          ],
          if (state.restoreNotes.isNotEmpty) ...<Widget>[
            NestedPanel(
              tone: SemanticTone.info,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: <Widget>[
                  const Text(
                    'Sobre a última restauração',
                    style: TextStyle(fontWeight: FontWeight.w700),
                  ),
                  for (final note in state.restoreNotes)
                    Padding(
                      padding: const EdgeInsets.only(top: 6),
                      child: Text(note),
                    ),
                  Align(
                    alignment: Alignment.centerRight,
                    child: TextButton(
                      onPressed: () => ref
                          .read(backupProvider.notifier)
                          .dismissRestoreNotes(),
                      child: const Text('Entendi'),
                    ),
                  ),
                ],
              ),
            ),
            const SizedBox(height: 12),
          ],
          SectionCard(
            title: 'Backup automático do NetMonitor',
            subtitle: plan?.storageDestinationName != null
                ? 'Destino: ${plan!.storageDestinationName} · a cada ${plan.backupIntervalHours} h · guarda ${plan.backupRetention} cópias'
                : 'Configure um destino para ativar cópias periódicas automáticas',
            icon: Icons.backup_outlined,
            iconTone: running
                ? SemanticTone.info
                : (plan?.lastBackupStatus == 'failed'
                      ? SemanticTone.error
                      : (active ? SemanticTone.success : SemanticTone.info)),
            trailing: plan == null
                ? null
                : SemanticChip(
                    label: running
                        ? 'Em andamento'
                        : (active ? 'Ativo' : 'Desativado'),
                    tone: running
                        ? SemanticTone.info
                        : (active
                              ? SemanticTone.success
                              : SemanticTone.warning),
                    compact: true,
                  ),
            child: state.loading && plan == null
                ? const LoadingStateView(
                    message: 'Carregando plano de backup...',
                  )
                : Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: <Widget>[
                      if (plan != null) ...<Widget>[
                        KeyValueRow(
                          label: 'Último backup',
                          value: _lastRunText(plan),
                        ),
                        KeyValueRow(
                          label: 'Próximo agendado',
                          value: _nextRunText(plan),
                        ),
                        if (!running &&
                            plan.lastBackupError != null &&
                            plan.lastBackupError!.isNotEmpty) ...<Widget>[
                          const SizedBox(height: 8),
                          NestedPanel(
                            tone: SemanticTone.error,
                            child: Text(plan.lastBackupError!),
                          ),
                        ],
                      ],
                      const SizedBox(height: 12),
                      SymmetricalActionBar(
                        spacing: 8,
                        runSpacing: 8,
                        primaryFullWidthWhenOdd: true,
                        children: <Widget>[
                          FilledButton.icon(
                            onPressed: storageId == null || running
                                ? null
                                : _runNow,
                            icon: running
                                ? const SizedBox(
                                    width: 16,
                                    height: 16,
                                    child: CircularProgressIndicator(
                                      strokeWidth: 2,
                                    ),
                                  )
                                : const Icon(Icons.play_arrow, size: 18),
                            label: Text(
                              cancelling
                                  ? 'Cancelando...'
                                  : running
                                  ? 'Fazendo backup...'
                                  : 'Fazer backup agora',
                            ),
                          ),
                          if (run != null &&
                              run.running &&
                              run.cancellable &&
                              !run.cancelling)
                            OutlinedButton.icon(
                              style: OutlinedButton.styleFrom(
                                foregroundColor: context.semanticColors.error,
                                side: BorderSide(
                                  color: context.semanticColors.error,
                                ),
                              ),
                              onPressed: () => _cancelRun(run),
                              icon: const Icon(
                                Icons.stop_circle_outlined,
                                size: 18,
                              ),
                              label: const Text('Cancelar backup'),
                            ),
                          OutlinedButton.icon(
                            style: OutlinedButton.styleFrom(
                              padding: const EdgeInsets.symmetric(
                                horizontal: 10,
                                vertical: 10,
                              ),
                            ),
                            // Sem o plano lido, salvar gravaria padrões por
                            // cima do que está configurado.
                            onPressed: plan == null
                                ? null
                                : () => _openPlanSheet(plan),
                            icon: const Icon(Icons.tune, size: 17),
                            label: const Text(
                              'Configurar plano',
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                            ),
                          ),
                          if (plan != null && storageId != null)
                            OutlinedButton.icon(
                              style: OutlinedButton.styleFrom(
                                padding: const EdgeInsets.symmetric(
                                  horizontal: 10,
                                  vertical: 10,
                                ),
                              ),
                              onPressed: () =>
                                  _openCopiesSheet(plan, storageId),
                              icon: const Icon(Icons.restore, size: 17),
                              label: const Text(
                                'Restaurar cópia',
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                              ),
                            ),
                        ],
                      ),
                    ],
                  ),
          ),
          const SizedBox(height: 14),
          SectionCard(
            title: 'Exportar arquivo de backup',
            subtitle:
                'Baixe apenas configurações (.json) ou o banco completo com histórico (.json.gz)',
            icon: Icons.download_outlined,
            iconTone: SemanticTone.primary,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                Text(
                  'Guarde junto a ENCRYPTION_KEY desta central: sem ela, as '
                  'senhas e chaves do arquivo não abrem em outra instalação.',
                  style: context.textTheme.bodySmall,
                ),
                const SizedBox(height: 10),
                if (state.exportError != null) ...<Widget>[
                  NestedPanel(
                    tone: SemanticTone.error,
                    child: Text(state.exportError!),
                  ),
                  const SizedBox(height: 10),
                ],
                SymmetricalActionBar(
                  spacing: 10,
                  runSpacing: 10,
                  threeColumnBreakpoint: 680,
                  children: <Widget>[
                    FilledButton.tonalIcon(
                      style: FilledButton.styleFrom(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 10,
                          vertical: 10,
                        ),
                      ),
                      onPressed: state.exporting
                          ? null
                          : () async {
                              final res = await ref
                                  .read(backupProvider.notifier)
                                  .exportConfig();
                              if (res == null || !context.mounted) return;
                              await saveOrShareBytes(
                                bytes: res.bytes,
                                filename: res.filename,
                                mimeType: 'application/json',
                                context: context,
                              );
                            },
                      icon: const Icon(Icons.description_outlined, size: 17),
                      label: Text(
                        state.exporting ? 'Exportando...' : 'Config (.json)',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                    OutlinedButton.icon(
                      style: OutlinedButton.styleFrom(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 10,
                          vertical: 10,
                        ),
                      ),
                      onPressed: state.isDownloadingFull
                          ? null
                          : () async {
                              final res = await ref
                                  .read(backupProvider.notifier)
                                  .downloadFull();
                              if (res == null || !context.mounted) return;
                              await saveOrShareBytes(
                                bytes: res.bytes,
                                filename:
                                    res.filename ??
                                    'netmonitor-backup-completo-${formatFileTimestamp()}.json.gz',
                                mimeType: res.contentType,
                                context: context,
                              );
                            },
                      icon: const Icon(Icons.archive_outlined, size: 17),
                      label: const Text(
                        'Banco (.json.gz)',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                  ],
                ),
                if (state.isDownloadingFull) ...<Widget>[
                  const SizedBox(height: 12),
                  NestedPanel(
                    tone: SemanticTone.info,
                    child: Row(
                      children: <Widget>[
                        const SizedBox(
                          width: 18,
                          height: 18,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        ),
                        const SizedBox(width: 10),
                        Expanded(
                          child: Text(
                            'Baixando backup completo (${formatBytes(state.fullDownloadReceivedBytes)})...',
                          ),
                        ),
                        TextButton(
                          onPressed: () => ref
                              .read(backupProvider.notifier)
                              .cancelFullDownload(),
                          child: const Text('Cancelar'),
                        ),
                      ],
                    ),
                  ),
                ],
              ],
            ),
          ),
          const SizedBox(height: 14),
          BackupFileRestoreCard(
            onRestored: (res) async {
              if (res.signInAgain) {
                await ref
                    .read(authProvider.notifier)
                    .logout(redirectTo: '/login?restaurado=1');
                if (context.mounted) context.go('/login?restaurado=1');
              } else if (context.mounted) {
                ScaffoldMessenger.of(context).showSnackBar(
                  SnackBar(
                    content: Text(
                      'Restauração concluída (${formatInteger(res.counts.totalRows)} registros).',
                    ),
                  ),
                );
              }
            },
          ),
          const SizedBox(height: 24),
        ],
      ),
    );
  }
}
