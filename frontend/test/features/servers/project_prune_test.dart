import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/core/models/agent_permission_models.dart';
import 'package:netmonitor_app/features/servers/models/project_prune_models.dart';
import 'package:netmonitor_app/features/servers/providers/project_prune_provider.dart';
import 'package:netmonitor_app/features/servers/utils/project_prune_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/project_prune_dialog.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

Map<String, dynamic> _planJson({
  List<String> blockers = const <String>[],
  List<Map<String, dynamic>>? removed,
}) => <String, dynamic>{
  'project': 'sgcv4',
  'workingDir': '/root/sgcv4',
  'kept': <Map<String, dynamic>>[
    <String, dynamic>{
      'path': 'docker-compose.yml',
      'kind': 'file',
      'bytes': 4096,
      'reason': 'compose_file',
    },
    <String, dynamic>{
      'path': 'docker/nginx',
      'kind': 'dir',
      'bytes': 8192,
      'reason': 'bind_mount',
    },
  ],
  'removed':
      removed ??
      <Map<String, dynamic>>[
        <String, dynamic>{'path': 'apps', 'kind': 'dir', 'bytes': 52428800},
        <String, dynamic>{'path': '.git', 'kind': 'dir', 'bytes': 1048576},
      ],
  'keptBytes': 12288,
  'removedBytes': 53477376,
  'blockers': blockers,
  'warnings': <String>['O .git sai junto'],
  'token': 'a' * 64,
};

Future<void> _pump(
  WidgetTester tester, {
  required List<String> policy,
  required Future<ProjectPrunePlan> Function() loadPlan,
  Future<void> Function(String, String)? prune,
  ProjectPruneRun? run,
  bool settle = true,
}) async {
  tester.view.physicalSize = const Size(1000, 1600);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(
    MaterialApp(
      theme: AppTheme.dark(),
      home: Scaffold(
        body: SingleChildScrollView(
          child: ProjectPruneDialogBody(
            project: 'sgcv4',
            hostPolicy: policy,
            loadPlan: loadPlan,
            prune: prune ?? (_, _) async {},
            run: run,
            onClose: () {},
          ),
        ),
      ),
    ),
  );
  // Com a limpeza em andamento o indicador gira para sempre.
  if (settle) {
    await tester.pumpAndSettle();
  } else {
    await tester.pump();
  }
}

Map<String, dynamic> _runJson({
  String state = 'running',
  String stage = 'removing',
  String? error,
}) => <String, dynamic>{
  'runId': 'r1',
  'hostKey': 'agent-1',
  'project': 'sgcv4',
  'state': state,
  'stage': stage,
  'removed': state == 'succeeded' ? 2 : null,
  'freedBytes': state == 'succeeded' ? 53477376 : null,
  'error': error,
  'startedBy': 'Ana',
  'startedAt': '2026-12-23T10:00:00Z',
};

void main() {
  test(
    'modelo lê a prévia e só libera com algo a remover e sem impedimento',
    () {
      final plan = ProjectPrunePlan.fromJson(_planJson());
      expect(plan.removed.map((e) => e.path), <String>['apps', '.git']);
      expect(plan.kept.first.reason, 'compose_file');
      expect(plan.canPrune, isTrue);
      expect(
        ProjectPrunePlan.fromJson(_planJson(blockers: <String>['x'])).canPrune,
        isFalse,
      );
      expect(
        ProjectPrunePlan.fromJson(
          _planJson(removed: <Map<String, dynamic>>[]),
        ).canPrune,
        isFalse,
      );
    },
  );

  test('linha AGENT_ALLOW acrescenta a permissão sem repetir', () {
    expect(
      buildAgentAllowLine(<String>['read', 'update'], 'cleanup'),
      'AGENT_ALLOW=read,update,cleanup',
    );
    expect(
      buildAgentAllowLine(<String>[], 'cleanup'),
      'AGENT_ALLOW=read,lifecycle,monitor,discovery,cleanup',
    );
    expect(
      buildAgentAllowLine(<String>['read', 'cleanup'], 'cleanup'),
      'AGENT_ALLOW=read,cleanup',
    );
    expect(pruneConfirmationMatches(' sgcv4 ', 'sgcv4'), isTrue);
    expect(pruneConfirmationMatches('sgc', 'sgcv4'), isFalse);
    expect(pruneKeepReasonLabel('bind_mount'), 'Montado no container');
  });

  testWidgets('sem a permissão cleanup explica e mostra a linha para copiar', (
    tester,
  ) async {
    var loaded = false;
    await _pump(
      tester,
      policy: const <String>['read', 'lifecycle'],
      loadPlan: () async {
        loaded = true;
        return ProjectPrunePlan.fromJson(_planJson());
      },
    );
    expect(loaded, isFalse, reason: 'não consulta o agente sem a permissão');
    expect(find.textContaining('AGENT_ALLOW=read,lifecycle,cleanup'), findsOne);
  });

  testWidgets('prévia lista o que sai e o que fica e exige o nome digitado', (
    tester,
  ) async {
    String? sentToken;
    String? sentConfirm;
    await _pump(
      tester,
      policy: const <String>['read', 'cleanup'],
      loadPlan: () async => ProjectPrunePlan.fromJson(_planJson()),
      prune: (token, confirm) async {
        sentToken = token;
        sentConfirm = confirm;
      },
    );

    expect(find.text('O que sai (2)'), findsOne);
    expect(find.text('O que fica (2)'), findsOne);
    expect(find.text('apps'), findsOne);
    expect(find.text('Montado no container'), findsOne);
    expect(find.text('O .git sai junto'), findsOne);

    final button = find.widgetWithText(FilledButton, 'Limpar resíduo');
    expect(tester.widget<FilledButton>(button).onPressed, isNull);

    await tester.enterText(find.byType(TextField), 'sgcv4');
    await tester.pump();
    expect(tester.widget<FilledButton>(button).onPressed, isNotNull);

    await tester.tap(button);
    await tester.pumpAndSettle();
    expect(sentToken, 'a' * 64);
    expect(sentConfirm, 'sgcv4');
  });

  testWidgets('reaberta no meio mostra o andamento e depois o resultado', (
    tester,
  ) async {
    var loads = 0;
    Future<ProjectPrunePlan> plan() async {
      loads++;
      return ProjectPrunePlan.fromJson(_planJson());
    }

    const policy = <String>['cleanup'];
    await _pump(
      tester,
      policy: policy,
      loadPlan: plan,
      run: ProjectPruneRun.fromJson(_runJson()),
      settle: false,
    );
    expect(find.textContaining('removendo o resíduo'), findsOne);
    expect(find.textContaining('Pode fechar esta tela'), findsOne);
    expect(loads, 0, reason: 'não mede a pasta que está sendo limpa');

    await _pump(
      tester,
      policy: policy,
      loadPlan: plan,
      run: ProjectPruneRun.fromJson(_runJson(state: 'succeeded')),
    );
    expect(find.textContaining('2 itens removidos'), findsOne);
    expect(find.text('Refazer a prévia'), findsNothing);
    expect(loads, 0);
  });

  testWidgets('a falha explica e oferece uma prévia nova', (tester) async {
    Future<void> show(ProjectPruneRun run, {bool settle = true}) => _pump(
      tester,
      policy: const <String>['cleanup'],
      loadPlan: () async => ProjectPrunePlan.fromJson(_planJson()),
      run: run,
      settle: settle,
    );
    await show(ProjectPruneRun.fromJson(_runJson()), settle: false);
    await show(
      ProjectPruneRun.fromJson(
        _runJson(state: 'failed', error: 'O agente caiu'),
      ),
    );
    expect(find.text('O agente caiu'), findsOne);
    await tester.tap(find.text('Refazer a prévia'));
    await tester.pumpAndSettle();
    expect(find.text('O que sai (2)'), findsOne);
    expect(find.textContaining('Última limpeza'), findsOne);
  });

  test('o snapshot do SSE guarda o andamento por projeto, sem HTTP', () {
    final container = ProviderContainer();
    addTearDown(container.dispose);
    final notifier = container.read(projectPrunesProvider.notifier);
    ProjectPruneRun? run() =>
        container.read(projectPrunesProvider)['agent-1/sgcv4'];

    notifier.applyPayload(<String, dynamic>{'state': 'running'});
    expect(container.read(projectPrunesProvider), isEmpty);
    notifier.applyPayload(_runJson(state: 'succeeded'));
    // A resposta do pedido, atrasada, não volta o que já terminou.
    notifier.accept(ProjectPruneRun.fromJson(_runJson()));
    expect(run()?.succeeded, isTrue);
    expect(
      pruneResultText(ProjectPruneRun.fromJson(_runJson()).asLost()),
      contains('prévia de novo'),
    );
  });

  testWidgets('sem sinal da central, a limpeza deixa de contar', (
    tester,
  ) async {
    final container = ProviderContainer();
    addTearDown(container.dispose);
    final notifier = container.read(projectPrunesProvider.notifier);
    ProjectPruneRun run() =>
        container.read(projectPrunesProvider)['agent-1/sgcv4']!;

    notifier.applyPayload(_runJson());
    await tester.pump(const Duration(seconds: 100));
    notifier.applyPayload(_runJson());
    await tester.pump(const Duration(seconds: 100));
    expect(run().isRunning, isTrue, reason: 'cada sinal renova o prazo');
    await tester.pump(projectPruneSilence);
    expect(run().isLost, isTrue);
  });

  testWidgets('impedimento aparece e não há botão de limpar', (tester) async {
    await _pump(
      tester,
      policy: const <String>['cleanup'],
      loadPlan: () async => ProjectPrunePlan.fromJson(
        _planJson(blockers: <String>['O compose ainda compila (api)']),
      ),
    );
    expect(find.text('O compose ainda compila (api)'), findsOne);
    expect(find.widgetWithText(FilledButton, 'Limpar resíduo'), findsNothing);
    expect(find.byType(TextField), findsNothing);
  });
}
