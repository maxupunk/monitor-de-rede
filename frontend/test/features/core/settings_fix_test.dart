import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/core/presentation/settings/core_settings_cards.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'support/fake_core_api.dart';

Map<String, dynamic> _address(
  String id,
  String label, {
  String? value,
  String? detected,
  String kind = '',
  bool overridden = false,
}) => <String, dynamic>{
  'id': id,
  'kind': kind.isEmpty ? id : kind,
  'label': label,
  'description': label,
  'value': value,
  'detected': detected,
  'overridden': overridden,
  'source': '',
  'https': false,
};

Map<String, dynamic> _addresses() => <String, dynamic>{
  'data': <Object>[
    _address('lan', 'Rede local', value: '192.168.0.9', overridden: true),
    _address('custom:1', 'Filial', value: '172.20.0.5', kind: 'custom'),
  ],
  'preferredId': 'custom:1',
  'domainHttps': false,
};

const Size _phone = Size(360, 1600);

void main() {
  setUp(() => SharedPreferences.setMockInitialValues(<String, Object>{}));

  group('Preferências', () {
    testWidgets('sem ler o que está gravado, não oferece salvar os padrões', (
      tester,
    ) async {
      var fail = true;
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /settings': (_) => fail
            ? const FakeFailure('Banco fora do ar')
            : <String, dynamic>{
                'defaultPingIntervalSeconds': 300,
                'autoDiscoveryEnabled': false,
              },
      });
      await pumpCore(
        tester,
        coreContainer(api),
        const SingleChildScrollView(child: PreferencesCard()),
        size: _phone,
      );
      expect(find.text('Banco fora do ar'), findsOneWidget);
      expect(find.text('Salvar preferências'), findsNothing);

      fail = false;
      await tester.tap(find.text('Tentar novamente'));
      await tester.pumpAndSettle();
      expect(find.text('300'), findsOneWidget);
      expect(tester.widget<Switch>(find.byType(Switch)).value, isFalse);
      expect(tester.takeException(), isNull);
    });

    testWidgets('valor fora da faixa é recusado, não trocado em silêncio', (
      tester,
    ) async {
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /settings': (_) => <String, dynamic>{
          'defaultPingIntervalSeconds': 60,
          'autoDiscoveryEnabled': true,
        },
        'PUT /settings': (_) => const FakeFailure('Sem permissão', status: 403),
      });
      await pumpCore(
        tester,
        coreContainer(api),
        const SingleChildScrollView(child: PreferencesCard()),
      );
      await tester.enterText(find.byType(TextFormField), '5');
      await tester.tap(find.text('Salvar preferências'));
      await tester.pumpAndSettle();
      expect(api.to('PUT /settings'), isEmpty);
      expect(
        find.text('Use um número inteiro entre 10 e 86400 segundos.'),
        findsOneWidget,
      );

      await tester.enterText(find.byType(TextFormField), '90');
      await tester.tap(find.text('Salvar preferências'));
      await tester.pumpAndSettle();
      expect(api.to('PUT /settings'), hasLength(1));
      expect(find.text('Sem permissão'), findsOneWidget);
      expect(find.text('90'), findsOneWidget, reason: 'a edição fica');
    });
  });

  group('Endereços do servidor', () {
    testWidgets('lista não lida não abre o formulário que a apagaria', (
      tester,
    ) async {
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /server-addresses': (_) => const FakeFailure('Sem resposta'),
      });
      await pumpCore(
        tester,
        coreContainer(api),
        const SingleChildScrollView(child: ServerAddressesCard()),
      );
      expect(find.text('Sem resposta'), findsOneWidget);
      await tester.tap(find.text('Editar'));
      await tester.pumpAndSettle();
      expect(find.text('Salvar endereços'), findsNothing);
    });

    testWidgets('recusa ao salvar aparece no formulário, que continua aberto', (
      tester,
    ) async {
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /server-addresses': (_) => _addresses(),
        'PUT /server-addresses': (_) =>
            const FakeFailure('`localhost` não serve', status: 422),
      });
      await pumpCore(
        tester,
        coreContainer(api),
        const SingleChildScrollView(child: ServerAddressesCard()),
        size: _phone,
      );
      await tester.tap(find.text('Editar'));
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.text('Salvar endereços'));
      await tester.tap(find.text('Salvar endereços'));
      await tester.pumpAndSettle();
      expect(find.text('`localhost` não serve'), findsOneWidget);
      expect(find.text('Salvar endereços'), findsOneWidget);
      expect(tester.takeException(), isNull);
    });

    testWidgets('remover o endereço padrão volta o seletor ao automático', (
      tester,
    ) async {
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /server-addresses': (_) => _addresses(),
      });
      await pumpCore(
        tester,
        coreContainer(api),
        const SingleChildScrollView(child: ServerAddressesCard()),
      );
      await tester.tap(find.text('Editar'));
      await tester.pumpAndSettle();
      expect(find.text('Automático'), findsNothing);
      await tester.tap(find.byTooltip('Remover endereço'));
      await tester.pumpAndSettle();
      expect(find.text('Automático'), findsOneWidget);
    });
  });

  testWidgets('excluir perfil SNMP pede confirmação e mostra a recusa', (
    tester,
  ) async {
    final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
      'GET /snmp/profiles': (_) => <Object>[
        <String, dynamic>{
          'id': 'meu',
          'name': 'Meu perfil',
          'vendor': 'ACME',
          'category': 'router',
          'sensors': <Object>[],
          'isBuiltin': false,
        },
      ],
      'DELETE /snmp/profiles/meu': (_) =>
          const FakeFailure('Perfil em uso', status: 409),
    });
    await pumpCore(
      tester,
      coreContainer(api),
      const SingleChildScrollView(child: CoreCatalogsCard()),
    );
    await tester.tap(find.byTooltip('Excluir perfil'));
    await tester.pumpAndSettle();
    expect(api.to('DELETE /snmp/profiles/meu'), isEmpty);
    await tester.tap(find.text('Excluir'));
    await tester.pumpAndSettle();
    expect(api.to('DELETE /snmp/profiles/meu'), hasLength(1));
    expect(find.text('Perfil em uso'), findsOneWidget);
  });
}
