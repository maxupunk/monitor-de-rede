import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/models/registry_models.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/providers/registry_provider.dart';
import 'package:netmonitor_app/features/servers/widgets/deploy_dialogs.dart';
import 'package:netmonitor_app/features/servers/widgets/registry/registry_aliases_card.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _Deploys extends DeploysNotifier {
  final List<String> previews = <String>[];
  final List<String> changes = <String>[];
  bool refuse = false;

  @override
  DeploysState build() => const DeploysState();

  @override
  Future<DeployIdentifierChange> previewIdentifier(int id, String slug) async {
    previews.add(slug);
    return DeployIdentifierChange.fromJson(<String, dynamic>{
      'to': slug,
      'namespaceFrom': 'loja',
      'namespaceTo': slug,
      'repositories': const <Map<String, dynamic>>[
        <String, dynamic>{'from': 'loja/api', 'to': 'mercado/api'},
      ],
      'containers': const <Map<String, dynamic>>[
        <String, dynamic>{
          'host': 'Servidor A',
          'container': 'loja-api',
          'image': '10.8.0.1:3333/loja/api:main',
        },
      ],
      'containersKnown': true,
    });
  }

  @override
  Future<void> changeIdentifier(int id, String slug) async {
    if (refuse) throw StateError('ocupado');
    changes.add(slug);
  }
}

class _Registry extends RegistryNotifier {
  final List<int> released = <int>[];

  @override
  RegistryState build() => const RegistryState();

  @override
  Future<List<RegistryAliasToken>> aliasTokens(int id) async =>
      const <RegistryAliasToken>[
        RegistryAliasToken(
          name: 'notebook',
          owner: 'Ana',
          from: <String>['loja/*'],
          to: <String>['mercado/*'],
        ),
      ];

  @override
  Future<void> releaseAlias(int id) async => released.add(id);
}

Future<void> _pump(
  WidgetTester tester,
  List<Override> overrides,
  Widget child,
) async {
  tester.view.physicalSize = const Size(360, 1000);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(
    ProviderScope(
      overrides: overrides,
      child: MaterialApp(
        theme: AppTheme.light(),
        home: Scaffold(body: SingleChildScrollView(child: child)),
      ),
    ),
  );
  await tester.pumpAndSettle();
}

void main() {
  final application = DeployApplicationView.fromJson(const <String, dynamic>{
    'id': 3,
    'name': 'Loja',
    'slug': 'loja',
  });

  Future<void> open(WidgetTester tester, _Deploys deploys) async {
    await _pump(
      tester,
      <Override>[deploysProvider.overrideWith(() => deploys)],
      Builder(
        builder: (context) => TextButton(
          onPressed: () =>
              showDeployIdentifierDialog(context, application: application),
          child: const Text('abrir'),
        ),
      ),
    );
    await tester.tap(find.text('abrir'));
    await tester.pumpAndSettle();
  }

  testWidgets('mostra o que muda e o que refazer antes de trocar', (
    tester,
  ) async {
    final deploys = _Deploys();
    await open(tester, deploys);
    expect(find.text('Trocar identificador'), findsNothing);

    await tester.enterText(find.byType(TextField), 'Mercado');
    await tester.pump();
    await tester.tap(find.text('Ver o que muda'));
    await tester.pumpAndSettle();
    expect(deploys.previews, <String>['mercado']);
    expect(find.textContaining('loja/api → mercado/api'), findsOneWidget);
    expect(find.textContaining('docker push'), findsOneWidget);
    expect(find.textContaining('loja-api em Servidor A'), findsOneWidget);
    expect(deploys.changes, isEmpty);

    // Editar de novo invalida o que foi mostrado.
    await tester.enterText(find.byType(TextField), 'feira');
    await tester.pump();
    expect(find.text('Trocar identificador'), findsNothing);
    await tester.tap(find.text('Ver o que muda'));
    await tester.pumpAndSettle();
    await tester.ensureVisible(find.text('Trocar identificador'));
    await tester.tap(find.text('Trocar identificador'));
    await tester.pumpAndSettle();
    expect(deploys.changes, <String>['feira']);
    expect(find.byType(TextField), findsNothing, reason: 'fechou');
  });

  testWidgets('a recusa fica no diálogo, com o que foi digitado', (
    tester,
  ) async {
    final deploys = _Deploys()..refuse = true;
    await open(tester, deploys);
    await tester.enterText(find.byType(TextField), 'mercado');
    await tester.pump();
    await tester.tap(find.text('Ver o que muda'));
    await tester.pumpAndSettle();
    await tester.ensureVisible(find.text('Trocar identificador'));
    await tester.tap(find.text('Trocar identificador'));
    await tester.pumpAndSettle();
    expect(find.text('mercado'), findsOneWidget);
    expect(deploys.changes, isEmpty);
  });

  testWidgets('liberar o nome antigo mostra quem o usa e pede confirmação', (
    tester,
  ) async {
    final registry = _Registry();
    const alias = RegistryNamespaceAlias(
      id: 5,
      namespace: 'loja',
      target: 'mercado',
      containersKnown: true,
      containers: <RegistryNamedContainer>[
        RegistryNamedContainer(
          host: 'Servidor A',
          container: 'loja-api',
          image: '10.8.0.1:3333/loja/api:main',
        ),
      ],
    );
    final overrides = <Override>[registryProvider.overrideWith(() => registry)];
    await _pump(
      tester,
      overrides,
      const RegistryAliasesCard(
        aliases: <RegistryNamespaceAlias>[alias],
        canAdmin: true,
      ),
    );
    expect(find.text('loja/ → mercado/'), findsOneWidget);
    await tester.tap(find.text('Liberar nome'));
    await tester.pumpAndSettle();
    expect(registry.released, isEmpty);
    expect(
      find.textContaining('notebook (Ana): loja/* → mercado/*'),
      findsOneWidget,
    );
    await tester.tap(find.widgetWithText(FilledButton, 'Liberar nome'));
    await tester.pumpAndSettle();
    expect(registry.released, <int>[5]);
  });
}
