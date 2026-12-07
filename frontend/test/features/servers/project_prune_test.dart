import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/core/models/agent_permission_models.dart';
import 'package:netmonitor_app/features/servers/models/project_prune_models.dart';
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
  Future<ProjectPruneOutcome> Function(String, String)? prune,
  void Function(ProjectPruneOutcome?)? onClose,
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
            prune:
                prune ??
                (_, _) async =>
                    const ProjectPruneOutcome(removed: 0, freedBytes: 0),
            onClose: onClose ?? (_) {},
          ),
        ),
      ),
    ),
  );
  await tester.pumpAndSettle();
}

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
    ProjectPruneOutcome? closed;
    await _pump(
      tester,
      policy: const <String>['read', 'cleanup'],
      loadPlan: () async => ProjectPrunePlan.fromJson(_planJson()),
      prune: (token, confirm) async {
        sentToken = token;
        sentConfirm = confirm;
        return const ProjectPruneOutcome(removed: 2, freedBytes: 53477376);
      },
      onClose: (outcome) => closed = outcome,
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
    // O diálogo de verdade fecha em `onClose`; aqui o indicador seguiria girando.
    await tester.pump();
    await tester.pump();
    expect(sentToken, 'a' * 64);
    expect(sentConfirm, 'sgcv4');
    expect(closed?.removed, 2);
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
