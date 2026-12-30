import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/ai/data/ai_repository.dart';
import 'package:netmonitor_app/features/ai/models/ai_models.dart';
import 'package:netmonitor_app/features/ai/providers/ai_providers.dart';
import 'package:netmonitor_app/features/ai/widgets/ai_settings_card.dart';
import 'package:netmonitor_app/features/ai/widgets/decider_settings_card.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

import 'ai_test_fakes.dart';

/// Decisor falso: cada consulta de modelos responde quando o teste quiser.
class _FakeDeciderRepository extends FakeAiRepository {
  final List<(String, Completer<DeciderModelsResponse>)> modelCalls =
      <(String, Completer<DeciderModelsResponse>)>[];
  Object? deciderError;
  AiDeciderSettings deciderSettings = const AiDeciderSettings(
    enabled: true,
    model: 'gravado:v1',
  );

  @override
  Future<AiDeciderSettings> fetchDeciderSettings() async {
    if (deciderError != null) throw deciderError!;
    return deciderSettings;
  }

  @override
  Future<List<DeciderProviderView>> fetchDeciderProviders() async =>
      const <DeciderProviderView>[];

  @override
  Future<DeciderModelsResponse> fetchDeciderModels(AiDeciderSettings decider) {
    final gate = Completer<DeciderModelsResponse>();
    modelCalls.add((decider.provider, gate));
    return gate.future;
  }

  @override
  Future<void> warmUpDeciderModel(AiDeciderSettings decider) async {}
}

ProviderContainer _container(
  AiRepository repo, {
  UserRole role = UserRole.admin,
}) {
  final container = ProviderContainer(
    overrides: [
      aiRepositoryProvider.overrideWithValue(repo),
      authProvider.overrideWith(() => FakeAuth(role: role)),
    ],
  );
  addTearDown(container.dispose);
  return container;
}

Future<void> _pump(
  WidgetTester tester,
  ProviderContainer container,
  Widget card,
) async {
  tester.view.physicalSize = const Size(360, 3000);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(
    UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        theme: AppTheme.light(),
        home: Scaffold(body: SingleChildScrollView(child: card)),
      ),
    ),
  );
  await tester.pump();
  await tester.pump();
  await tester.pump();
}

void main() {
  group('AiSettingsCard', () {
    testWidgets('sem a configuração gravada não dá para salvar os padrões', (
      tester,
    ) async {
      final repo = FakeAiRepository()..settingsError = const NetworkException();
      await _pump(tester, _container(repo), const AiSettingsCard());
      expect(find.text('Salvar'), findsNothing);

      repo.settingsError = null;
      await tester.tap(find.text('Tentar novamente'));
      await tester.pumpAndSettle();
      expect(find.text('Salvar'), findsOneWidget);
    });

    testWidgets(
      'a chave salva não aparece como texto, é mantida e pode ser trocada',
      (tester) async {
        final repo = FakeAiRepository()
          ..settings = const AiSettings(
            enabled: true,
            activeDriver: 'openrouter',
            openrouterApiKey: aiSecretMask,
            customSystemPrompt: 'Fale de BGP',
          );
        await _pump(tester, _container(repo), const AiSettingsCard());
        final key = find.widgetWithText(TextField, 'Chave de API OpenRouter');
        expect(tester.widget<TextField>(key).controller!.text, isEmpty);
        expect(find.textContaining('Chave salva na central'), findsOneWidget);

        await tester.enterText(
          find.widgetWithText(
            TextField,
            'Instruções personalizadas (opcional)',
          ),
          '',
        );
        await tester.tap(find.text('Salvar'));
        await tester.pumpAndSettle();
        expect(repo.saved!.openrouterApiKey, aiSecretMask);
        expect(repo.saved!.customSystemPrompt, isNull);

        await tester.enterText(key, 'sk-nova');
        await tester.tap(find.text('Salvar'));
        await tester.pumpAndSettle();
        expect(repo.saved!.openrouterApiKey, 'sk-nova');
        expect(tester.takeException(), isNull);
      },
    );

    testWidgets(
      'Google: a chave é conferida antes de salvar e escolhe o modelo',
      (tester) async {
        final repo = FakeAiRepository()
          ..settings = const AiSettings(enabled: true, activeDriver: 'google');
        await _pump(tester, _container(repo), const AiSettingsCard());
        expect(find.text('Criar chave no Google AI Studio'), findsOneWidget);
        expect(find.textContaining('não aceitou'), findsNothing);

        final key = find.widgetWithText(TextField, 'Chave de API do Google');
        await tester.enterText(key, 'errada');
        await tester.pump();
        await tester.tap(find.text('Conectar'));
        await tester.pumpAndSettle();
        expect(find.textContaining('não aceitou esta chave'), findsOneWidget);
        expect(repo.saved, isNull);

        await tester.enterText(key, FakeAiRepository.goodGoogleKey);
        await tester.pump();
        await tester.tap(find.text('Conectar'));
        await tester.pumpAndSettle();
        expect(find.textContaining('Chave aceita: 1 modelo'), findsOneWidget);
        expect(find.text('Tem uso gratuito'), findsOneWidget);

        await tester.tap(find.text('Salvar'));
        await tester.pumpAndSettle();
        expect(repo.saved!.googleApiKey, FakeAiRepository.goodGoogleKey);
        // O modelo padrão não existe nesta conta: vale o que ela tem.
        expect(repo.saved!.googleModel, 'gemini-3.5-flash-lite');
        expect(tester.takeException(), isNull);
      },
    );

    testWidgets('chave que a central não abre pede para digitar de novo', (
      tester,
    ) async {
      final repo = FakeAiRepository()
        ..settings = AiSettings.fromJson(const <String, dynamic>{
          'enabled': true,
          'activeDriver': 'openrouter',
          'openrouterApiKey': aiSecretMask,
          'openrouterApiKeyUnreadable': true,
        });
      await _pump(tester, _container(repo), const AiSettingsCard());
      expect(find.textContaining('Digite a chave de novo'), findsOneWidget);
      expect(find.textContaining('Chave salva na central'), findsNothing);

      repo.settings = const AiSettings(
        enabled: true,
        activeDriver: 'openrouter',
        openrouterApiKey: aiSecretMask,
      );
      await tester.enterText(
        find.widgetWithText(TextField, 'Chave de API OpenRouter'),
        'sk-nova',
      );
      await tester.tap(find.text('Salvar'));
      await tester.pumpAndSettle();
      expect(repo.saved!.openrouterApiKey, 'sk-nova');
      expect(tester.takeException(), isNull);
    });

    testWidgets('quem não administra vê a configuração, sem formulário', (
      tester,
    ) async {
      await _pump(
        tester,
        _container(FakeAiRepository(), role: UserRole.operator),
        const AiSettingsCard(),
      );
      expect(find.textContaining('Apenas administradores'), findsOneWidget);
      expect(find.text('Salvar'), findsNothing);
      expect(find.byType(Switch), findsNothing);
    });
  });

  group('Decisor', () {
    testWidgets('a consulta lenta do provedor não apaga o que foi editado', (
      tester,
    ) async {
      final repo = _FakeDeciderRepository();
      await _pump(tester, _container(repo), const DeciderSettingsCard());
      final model = find.widgetWithText(TextField, '2. Modelo do Decisor');
      expect(tester.widget<TextField>(model).controller!.text, 'gravado:v1');
      await tester.enterText(model, 'editado:v2');
      repo.modelCalls.single.$2.complete(
        const DeciderModelsResponse(
          online: false,
          errorMessage: 'Conexão recusada em ollaya:11435',
        ),
      );
      await tester.pump();
      await tester.pump();
      expect(tester.widget<TextField>(model).controller!.text, 'editado:v2');
      expect(find.textContaining('Conexão recusada'), findsOneWidget);
    });

    testWidgets('chave ilegível aparece também no Ollaya, onde é opcional', (
      tester,
    ) async {
      final repo = _FakeDeciderRepository()
        ..deciderSettings = AiDeciderSettings.fromJson(const <String, dynamic>{
          'provider': 'ollaya',
          'apiKey': aiSecretMask,
          'apiKeyUnreadable': true,
        });
      await _pump(tester, _container(repo), const DeciderSettingsCard());
      expect(find.textContaining('Digite a chave de novo'), findsOneWidget);
      await tester.tap(find.byTooltip('Remover a chave salva'));
      await tester.pump();
      expect(find.textContaining('Digite a chave de novo'), findsNothing);
    });

    testWidgets('sem a configuração gravada, erro com nova tentativa', (
      tester,
    ) async {
      final repo = _FakeDeciderRepository()
        ..deciderError = const NetworkException();
      await _pump(tester, _container(repo), const DeciderSettingsCard());
      expect(find.text('Salvar Decisor'), findsNothing);
      expect(find.text('Tentar novamente'), findsOneWidget);
    });

    test('a resposta do provedor anterior não vence a do atual', () async {
      final repo = _FakeDeciderRepository();
      final container = _container(repo);
      final notifier = container.read(aiDeciderProvider.notifier);
      final first = notifier.loadModels(
        const AiDeciderSettings(provider: 'ollaya'),
      );
      final second = notifier.loadModels(
        const AiDeciderSettings(provider: 'openai'),
      );
      repo.modelCalls[1].$2.complete(const DeciderModelsResponse(online: true));
      await second;
      repo.modelCalls[0].$2.complete(
        const DeciderModelsResponse(online: false),
      );
      await first;
      expect(container.read(aiDeciderProvider).models?.online, isTrue);
    });

    test('modelo já na memória não fica "carregando" para sempre', () async {
      final repo = _FakeDeciderRepository();
      final container = _container(repo);
      final warming = container
          .read(aiDeciderProvider.notifier)
          .warmUp(const AiDeciderSettings(model: 'm:v1'));
      await Future<void>.delayed(Duration.zero);
      expect(container.read(aiDeciderProvider).modelState?.state, 'loading');
      repo.modelCalls.single.$2.complete(
        const DeciderModelsResponse(online: true, loaded: <String>['m:v1']),
      );
      await warming;
      expect(container.read(aiDeciderProvider).modelState?.state, 'ready');
    });
  });
}
