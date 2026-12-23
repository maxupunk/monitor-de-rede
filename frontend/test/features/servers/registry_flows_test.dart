import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/models/registry_models.dart';
import 'package:netmonitor_app/features/servers/pages/registry_page.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/providers/registry_provider.dart';
import 'package:netmonitor_app/features/servers/utils/registry_presentation.dart';
import 'package:netmonitor_app/features/servers/widgets/registry/registry_modals_and_tabs.dart';
import 'package:netmonitor_app/features/servers/widgets/registry/registry_repository_sheets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _Auth extends AuthNotifier {
  @override
  AuthState build() => const AuthState(
    token: 't',
    initialized: true,
    user: AuthUser(id: 1, email: 'a@b.c', role: UserRole.admin),
  );
}

class _Deploys extends DeploysNotifier {
  @override
  DeploysState build() => DeploysState(
    overview: DeployOverview.fromJson(const <String, dynamic>{
      'applications': <Map<String, dynamic>>[
        <String, dynamic>{'id': 3, 'name': 'Loja', 'slug': 'loja'},
      ],
    }),
  );
}

class _Registry extends RegistryNotifier {
  final List<(int?, String)> added = <(int?, String)>[];
  final List<int> removed = <int>[];
  final List<RegistrySettings> saved = <RegistrySettings>[];
  bool failing = false;
  String scan = 'done';

  @override
  RegistryState build() => RegistryState(
    overview: RegistryOverview(
      settings: const RegistrySettings(keepVersions: 7, quotaGib: 30),
      usedBytes: 0,
      quotaBytes: 1,
      repositories: <RegistryRepositoryView>[
        RegistryRepositoryView.fromJson(const <String, dynamic>{
          'id': 1,
          'name': 'loja/api',
        }),
      ],
      feeds: const <RegistryFeedView>[],
    ),
    tokensLoaded: true,
    tokensError: 'Não foi possível carregar os tokens.',
    exceptionsLoaded: true,
    exceptions: <RegistryExceptionView>[
      RegistryExceptionView.fromJson(const <String, dynamic>{
        'id': 8,
        'advisory': 'CVE-2026-1',
        'reason': 'sem correção ainda',
        'expiresAt': '2027-01-01T00:00:00Z',
      }),
    ],
  );

  @override
  Future<void> fetchOverview() async {}

  @override
  Future<List<RegistryTokenView>> fetchTokens() async =>
      const <RegistryTokenView>[];

  @override
  Future<List<RegistryExceptionView>> fetchExceptions() async =>
      const <RegistryExceptionView>[];

  @override
  Future<void> addException({
    int? applicationId,
    required String advisory,
    required String reason,
    required int days,
  }) async => added.add((applicationId, advisory));

  @override
  Future<void> removeException(int id) async => removed.add(id);

  @override
  Future<void> saveSettings(RegistrySettings settings) async =>
      saved.add(settings);

  @override
  Future<int> collectGarbage() async => throw StateError('fora do ar');

  @override
  Future<List<RegistryFindingView>> versionFindings(int versionId) async =>
      const <RegistryFindingView>[];

  @override
  Future<List<RegistryFindingView>> rescanVersion(int versionId) async {
    scan = 'done';
    return const <RegistryFindingView>[];
  }

  @override
  Future<RegistryRepositoryDetail> repositoryDetail(int repositoryId) async {
    if (failing) throw StateError('fora do ar');
    return RegistryRepositoryDetail.fromJson(<String, dynamic>{
      'repository': const <String, dynamic>{'id': 1, 'name': 'loja/api'},
      'versions': <Map<String, dynamic>>[
        <String, dynamic>{
          'id': 1,
          'digest': 'sha256:abc',
          'tags': const <String>['v1'],
          'scan': <String, dynamic>{'status': scan},
        },
      ],
    });
  }
}

Future<void> _pump(
  WidgetTester tester,
  _Registry registry,
  Widget child,
) async {
  tester.view.physicalSize = const Size(360, 1000);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(
    ProviderScope(
      overrides: <Override>[
        authProvider.overrideWith(_Auth.new),
        deploysProvider.overrideWith(_Deploys.new),
        registryProvider.overrideWith(() => registry),
      ],
      child: MaterialApp(
        theme: AppTheme.light(),
        home: Scaffold(body: child),
      ),
    ),
  );
  await tester.pumpAndSettle();
}

Future<void> _tap(WidgetTester tester, Finder finder) async {
  await tester.ensureVisible(finder);
  await tester.pumpAndSettle();
  await tester.tap(finder);
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('a exceção pode valer para uma aplicação só, em 360 px', (
    tester,
  ) async {
    final registry = _Registry();
    await _pump(
      tester,
      registry,
      Builder(
        builder: (context) => TextButton(
          onPressed: () => showCreateRegistryExceptionSheet(context),
          child: const Text('abrir'),
        ),
      ),
    );
    await _tap(tester, find.text('abrir'));
    expect(find.textContaining('de todas as aplicações'), findsOneWidget);

    await _tap(tester, find.text('Todas as aplicações'));
    await _tap(tester, find.text('Loja').last);
    await tester.enterText(
      find.widgetWithText(TextField, 'Identificador OSV / CVE'),
      'CVE-2026-9',
    );
    await tester.enterText(
      find.widgetWithText(TextField, 'Justificativa (mín. 10 caracteres)'),
      'não usamos esse trecho',
    );
    expect(tester.takeException(), isNull);
    await _tap(tester, find.text('Registrar exceção'));
    expect(registry.added, <(int?, String)>[(3, 'CVE-2026-9')]);
  });

  testWidgets('remover a exceção pede confirmação', (tester) async {
    final registry = _Registry();
    await _pump(
      tester,
      registry,
      const RegistryPage(tab: kRegistryVulnerabilitiesTab),
    );
    await _tap(tester, find.byTooltip('Remover exceção'));
    expect(registry.removed, isEmpty);
    await _tap(tester, find.text('Remover exceção'));
    expect(registry.removed, <int>[8]);
  });

  testWidgets('falha ao carregar tokens não parece lista vazia', (
    tester,
  ) async {
    await _pump(tester, _Registry(), const RegistryPage());
    await _tap(tester, find.text('Tokens'));
    expect(find.text('Não foi possível carregar os tokens.'), findsOneWidget);
    expect(find.text('Nenhum token pessoal criado'), findsNothing);
  });

  testWidgets('configuração inválida é apontada e a limpeza diz a falha', (
    tester,
  ) async {
    final registry = _Registry();
    await _pump(tester, registry, const RegistryPage());
    await _tap(tester, find.text('Configurações'));

    await _tap(tester, find.text('Limpar agora (GC)'));
    await _tap(tester, find.text('Limpar agora'));
    expect(tester.takeException(), isNull);
    expect(find.byType(SnackBar), findsOneWidget);
    expect(find.text('Limpar agora (GC)'), findsOneWidget);

    final keep = find.widgetWithText(TextFormField, 'Versões mantidas (1–200)');
    await tester.enterText(keep, 'abc');
    await _tap(tester, find.text('Salvar configurações'));
    expect(registry.saved, isEmpty);
    expect(find.text('Use um número de 1 a 200.'), findsOneWidget);

    await tester.enterText(keep, '12');
    await _tap(tester, find.text('Salvar configurações'));
    expect(registry.saved.single.keepVersions, 12);
  });

  testWidgets('as versões se recuperam do erro e não somem numa recarga', (
    tester,
  ) async {
    final registry = _Registry()..failing = true;
    await _pump(
      tester,
      registry,
      const SingleChildScrollView(
        child: RegistryRepositoryDetailBody(repositoryId: 1, canAdmin: true),
      ),
    );
    registry.failing = false;
    await _tap(tester, find.text('Tentar novamente'));
    expect(find.text('v1'), findsOneWidget);

    registry
      ..failing = true
      ..refreshIfLoaded();
    await tester.pumpAndSettle();
    expect(find.text('v1'), findsOneWidget);
    expect(find.text('Tentar novamente'), findsOneWidget);
  });

  testWidgets('atualizar a página não reabre a imagem do link', (tester) async {
    await _pump(tester, _Registry(), const RegistryPage(repositoryId: 1));
    const sheet = 'Versões, tags imutáveis e varredura SBOM/OSV';
    expect(find.text(sheet), findsOneWidget);
    await _tap(tester, find.byTooltip('Fechar'));
    await _tap(tester, find.byTooltip('Atualizar'));
    expect(find.text(sheet), findsNothing);
  });

  testWidgets('analisar de novo atualiza o resultado mostrado', (tester) async {
    final registry = _Registry()..scan = 'failed';
    await _pump(
      tester,
      registry,
      const SingleChildScrollView(
        child: RegistryRepositoryDetailBody(repositoryId: 1, canAdmin: true),
      ),
    );
    await _tap(tester, find.text('Vulnerabilidades'));
    expect(find.text('A base de vulnerabilidades não respondeu'), findsWidgets);
    await _tap(tester, find.text('Analisar de novo'));
    expect(find.text('Nenhuma vulnerabilidade conhecida'), findsWidgets);
  });
}
