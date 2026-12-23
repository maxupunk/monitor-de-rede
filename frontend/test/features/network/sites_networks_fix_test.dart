import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/network/pages/networks_page.dart';
import 'package:netmonitor_app/features/network/pages/sites_page.dart';
import 'package:netmonitor_app/features/network/providers/sites_networks_provider.dart';

import 'support/fake_api.dart';

const Map<String, dynamic> _site = <String, dynamic>{'id': 1, 'name': 'Matriz'};
const Map<String, dynamic> _network = <String, dynamic>{
  'id': 7,
  'name': 'LAN',
  'cidr': '192.0.2.0/24',
  'siteId': 1,
  'dnsServers': <String>['192.0.2.53'],
  'scanEnabled': true,
  'scanInterval': 3600,
  'active': true,
  'usableHosts': 254,
};
const Map<String, dynamic> _device = <String, dynamic>{
  'id': 3,
  'name': 'Roteador',
  'type': 'router',
  'status': 'online',
  'siteId': 1,
  'networkId': 7,
};

FakeApi _api([Map<String, FakeHandler> extra = const <String, FakeHandler>{}]) {
  return FakeApi(<String, FakeHandler>{
    'GET /sites': (_) => <Object>[_site],
    'GET /networks': (_) => <Object>[_network],
    'GET /devices': (_) => <Object>[_device],
    'GET /probes': (_) => <Object>[],
    ...extra,
  });
}

void main() {
  group('Sites', () {
    testWidgets('a exclusão avisa que apaga dispositivos e redes do site', (
      tester,
    ) async {
      final api = _api(<String, FakeHandler>{'DELETE /sites/1': (_) => null});
      await pumpWithApi(tester, api, const SitesPage());
      await tester.tap(find.byTooltip('Excluir site'));
      await tester.pumpAndSettle();

      expect(find.textContaining('ficarão sem site'), findsNothing);
      expect(
        find.textContaining('1 dispositivo', findRichText: true),
        findsWidgets,
      );
      expect(find.textContaining('também são apagados'), findsOneWidget);
      expect(find.textContaining('não pode ser desfeita'), findsOneWidget);

      await tester.tap(find.text('Excluir tudo'));
      await tester.pumpAndSettle();
      // O que saiu junto no servidor sai também das listas em memória.
      expect(api.callsTo('GET /devices'), hasLength(2));
      expect(api.callsTo('GET /networks'), hasLength(2));
    });

    testWidgets('falha ao salvar aparece no formulário', (tester) async {
      final api = _api(<String, FakeHandler>{
        'POST /sites': (_) => const FakeFailure(422, <String, dynamic>{
          'message': 'Já existe um site com este nome.',
        }),
      });
      await pumpWithApi(tester, api, const SitesPage());
      await tester.tap(find.text('Novo Site'));
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(TextFormField).first, 'Matriz');
      await tester.tap(find.text('Criar site'));
      await tester.pumpAndSettle();
      expect(
        find.textContaining('Já existe um site com este nome.'),
        findsWidgets,
      );
      expect(find.text('Criar site'), findsOneWidget);
    });

    testWidgets('busca sem resultado não manda criar o primeiro site', (
      tester,
    ) async {
      await pumpWithApi(tester, _api(), const SitesPage());
      await tester.enterText(find.byType(TextField).first, 'zzz');
      await tester.pumpAndSettle();
      expect(find.text('Criar primeiro site'), findsNothing);
      expect(find.text('Limpar busca'), findsOneWidget);
    });

    testWidgets('falha ao atualizar com a lista na tela fica visível', (
      tester,
    ) async {
      var fail = false;
      final api = _api(<String, FakeHandler>{
        'GET /sites': (_) => fail
            ? const FakeFailure(500, <String, dynamic>{'message': 'quebrou'})
            : <Object>[_site],
      });
      final container = await pumpWithApi(tester, api, const SitesPage());
      fail = true;
      unawaited(container.read(sitesProvider.notifier).fetchSites());
      await tester.pumpAndSettle();
      expect(find.text('Matriz'), findsOneWidget);
      expect(find.text('Tentar novamente'), findsOneWidget);
    });
  });

  group('Redes IP', () {
    Future<void> openEdit(WidgetTester tester, FakeApi api) async {
      await pumpWithApi(tester, api, const NetworksPage());
      await tester.tap(find.byTooltip('Editar rede'));
      await tester.pumpAndSettle();
    }

    testWidgets('editar preserva os servidores DNS da rede', (tester) async {
      final api = _api(<String, FakeHandler>{
        'PUT /networks/7': (_) => _network,
      });
      await openEdit(tester, api);
      await tester.tap(find.text('Salvar'));
      await tester.pumpAndSettle();
      final body = api.callsTo('PUT /networks/7').single.json;
      expect(body['dnsServers'], <String>['192.0.2.53']);
      expect(body.containsKey('description'), isFalse);
    });

    testWidgets('o formulário não pede descrição, que o servidor não guarda', (
      tester,
    ) async {
      await openEdit(tester, _api());
      expect(find.text('Descrição'), findsNothing);
    });

    testWidgets('intervalo inválido é recusado antes de enviar', (
      tester,
    ) async {
      final api = _api(<String, FakeHandler>{
        'PUT /networks/7': (_) => _network,
      });
      await openEdit(tester, api);
      await tester.enterText(find.widgetWithText(TextFormField, '3600'), 'abc');
      await tester.tap(find.text('Salvar'));
      await tester.pumpAndSettle();
      expect(api.callsTo('PUT /networks/7'), isEmpty);
      expect(find.textContaining('número inteiro'), findsOneWidget);
    });

    test('CIDR segue a regra do servidor', () {
      expect(validateNetworkCidr('192.0.2.0/24'), isNull);
      expect(validateNetworkCidr('192.0.2.9'), isNull);
      expect(validateNetworkCidr('2001:db8::/120'), isNull);
      expect(validateNetworkCidr('10.0.0.0/7'), isNotNull);
      expect(validateNetworkCidr('2001:db8::/64'), isNotNull);
      expect(validateNetworkCidr('192.0.2.0/33'), isNotNull);
      expect(validateNetworkCidr('abc'), isNotNull);
      expect(validateNetworkCidr(''), isNotNull);
    });

    testWidgets('exclusão diz o impacto e mostra a falha', (tester) async {
      final api = _api(<String, FakeHandler>{
        'DELETE /networks/7': (_) => const FakeFailure(500, <String, dynamic>{
          'message': 'Rede em uso agora.',
        }),
      });
      await pumpWithApi(tester, api, const NetworksPage());
      await tester.tap(find.byTooltip('Excluir rede'));
      await tester.pumpAndSettle();
      expect(find.textContaining('1 dispositivo'), findsOneWidget);
      expect(find.textContaining('sem rede'), findsOneWidget);
      await tester.tap(find.text('Excluir'));
      await tester.pumpAndSettle();
      expect(find.byType(SnackBar), findsOneWidget);
    });

    testWidgets('busca sem resultado não diz que não há rede cadastrada', (
      tester,
    ) async {
      await pumpWithApi(tester, _api(), const NetworksPage());
      await tester.enterText(find.byType(TextField).first, 'zzz');
      await tester.pumpAndSettle();
      expect(find.text('Nenhuma rede IP cadastrada'), findsNothing);
      expect(find.text('Limpar filtros'), findsOneWidget);
    });
  });
}
