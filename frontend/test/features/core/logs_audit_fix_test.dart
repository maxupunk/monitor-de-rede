import 'dart:async';
import 'dart:io';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/network/sse_client.dart';
import 'package:netmonitor_app/core/network/sse_transport.dart';
import 'package:netmonitor_app/core/realtime/sse_service.dart';
import 'package:netmonitor_app/features/core/models/admin_models.dart';
import 'package:netmonitor_app/features/core/models/log_models.dart';
import 'package:netmonitor_app/features/core/models/monitor_models.dart';
import 'package:netmonitor_app/features/core/presentation/audit/audit_page.dart';
import 'package:netmonitor_app/features/core/presentation/logs/logs_page.dart';
import 'package:netmonitor_app/features/core/providers/audit_provider.dart';
import 'package:netmonitor_app/features/core/providers/logs_provider.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';

import 'support/fake_core_api.dart';

Map<String, dynamic> _entry(int id, {String message = 'link down'}) =>
    <String, dynamic>{
      'id': id,
      'sourceIp': '10.0.0.1',
      'receivedAt': '2026-12-01T10:00:00Z',
      'severity': 6,
      'severityLabel': 'informação',
      'topics': <String>[],
      'message': '$message $id',
    };

Map<String, dynamic> _page(Iterable<int> ids, {String? next}) =>
    <String, dynamic>{
      'data': <Object>[for (final id in ids) _entry(id)],
      'templates': <Object>[],
      'meta': <String, dynamic>{'nextCursor': next, 'hasMore': next != null},
    };

class _FakeTransport implements SseTransport {
  late void Function(String) message;
  late void Function(Object) fail;

  @override
  void connect({
    required Uri url,
    Map<String, String> headers = const <String, String>{},
    required VoidCallback onOpen,
    required void Function(String rawData) onMessage,
    required void Function(Object error) onError,
  }) {
    message = onMessage;
    fail = onError;
    onOpen();
  }

  @override
  void close() {}
}

/// Abre os streams dedicados num transporte de mentira.
class _FakeSse extends SseService {
  final List<_FakeTransport> transports = <_FakeTransport>[];
  final List<Map<String, String>> queries = <Map<String, String>>[];

  @override
  SseClient openCustomStream({
    required String path,
    Map<String, String> queryParameters = const <String, String>{},
  }) {
    queries.add(queryParameters);
    return SseClient(
      transportFactory: () {
        final transport = _FakeTransport();
        transports.add(transport);
        return transport;
      },
      backoffCalculator: (_) => Duration.zero,
    )..connect(urlBuilder: () => Uri.parse('http://127.0.0.1$path'));
  }
}

(ProviderContainer, _FakeSse) _tailContainer(FakeCoreApi api) {
  final sse = _FakeSse();
  final container = ProviderContainer(
    overrides: [
      apiClientProvider.overrideWithValue(api.client()),
      sseServiceProvider.overrideWith(() => sse),
    ],
  );
  addTearDown(container.dispose);
  return (container, sse);
}

List<int> _ids(ProviderContainer c) =>
    c.read(logsProvider).entries.map((e) => e.id).toList();

Future<void> _settle() =>
    Future<void>.delayed(const Duration(milliseconds: 40));

/// Os ids que o servidor aceita, lidos do código dele.
Set<String> _serverIds(String path, RegExp pattern) => pattern
    .allMatches(File('../backend/$path').readAsStringSync())
    .map((m) => m.group(1)!)
    .toSet();

void main() {
  group('Contrato com o servidor', () {
    test('as categorias de log são as que o servidor aceita', () {
      final server = _serverIds(
        'crates/core/src/classifier/log_category.rs',
        RegExp(r'^\s+\("([a-z_]+)", "', multiLine: true),
      );
      expect(server, isNotEmpty);
      expect(kLogCategories.map((c) => c.$1).toSet(), server);
    });

    test('todo recurso auditado tem rótulo na tela', () {
      final server = _serverIds(
        'crates/core/src/audit.rs',
        RegExp(r'ResourceType::\w+ => "([a-z_]+)"'),
      );
      expect(server, isNotEmpty);
      expect(kAuditResourceOptions.map((r) => r.$1).toSet(), server);
    });
  });

  group('Lista de logs', () {
    test('a resposta atrasada de uma busca não sobrescreve a nova', () async {
      final slow = Completer<Object?>();
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /logs': (c) => c.query['q'] == 'a' ? slow.future : _page(<int>[2]),
      });
      final container = coreContainer(api);
      final logs = container.read(logsProvider.notifier);

      final first = logs.applyFilters(const LogFilters(search: 'a'));
      await logs.applyFilters(const LogFilters(search: 'ab'));
      slow.complete(_page(<int>[1]));
      await first;

      expect(_ids(container), <int>[2]);
    });

    test('a falha de um filtro novo não deixa linhas de outro', () async {
      var down = false;
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /logs': (_) =>
            down ? const FakeFailure('Banco de logs fora') : _page(<int>[1]),
      });
      final container = coreContainer(api);
      final logs = container.read(logsProvider.notifier);
      await logs.fetchLogs();
      down = true;

      // Atualizar o mesmo filtro mantém a lista e mostra o erro.
      await logs.fetchLogs();
      expect(_ids(container), <int>[1]);
      expect(container.read(logsProvider).error, contains('Banco de logs'));

      await logs.applyFilters(const LogFilters(severity: 3));
      expect(_ids(container), isEmpty);
      expect(container.read(logsProvider).error, contains('Banco de logs'));
    });
  });

  group('Ao vivo', () {
    test('leva a busca e a categoria e recupera o que perdeu', () async {
      var page = _page(<int>[2, 1]);
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /logs': (_) => page,
      });
      final (container, sse) = _tailContainer(api);
      final logs = container.read(logsProvider.notifier);
      await logs.applyFilters(
        const LogFilters(search: 'link', category: 'link_change'),
      );
      logs.startTail();
      expect(sse.queries.single, <String, String>{
        'q': 'link',
        'category': 'link_change',
      });

      // A linha 3 chegou entre a página e a conexão.
      page = _page(<int>[3, 2, 1]);
      sse.transports.last.message('{"type":"stream:connected"}');
      await _settle();
      expect(_ids(container), <int>[3, 2, 1]);

      // Queda: a tela diz que está reconectando e, na volta, busca a 4.
      page = _page(<int>[4, 3, 2, 1]);
      sse.transports.last.fail(Exception('queda'));
      await Future<void>.delayed(Duration.zero);
      expect(container.read(logsProvider).tailing, isTrue);
      await _settle();
      sse.transports.last.message('{"type":"stream:connected"}');
      await _settle();
      expect(container.read(logsProvider).tailReconnecting, isFalse);
      expect(_ids(container), <int>[4, 3, 2, 1]);
    });

    test('com um buraco maior que a página a lista recomeça nela', () async {
      var page = _page(<int>[2, 1]);
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /logs': (_) => page,
      });
      final (container, sse) = _tailContainer(api);
      final logs = container.read(logsProvider.notifier);
      await logs.fetchLogs();
      logs.startTail();
      page = _page(<int>[901, 900], next: 'c900');
      sse.transports.last.message('{"type":"stream:resync"}');
      await _settle();
      expect(_ids(container), <int>[901, 900]);
      expect(container.read(logsProvider).nextCursor, 'c900');
    });

    test('mudar o filtro mantém o ao vivo ligado, já com o filtro', () async {
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /logs': (_) => _page(<int>[1]),
      });
      final (container, sse) = _tailContainer(api);
      final logs = container.read(logsProvider.notifier);
      logs.startTail();
      final change = logs.applyFilters(const LogFilters(severity: 3));
      expect(container.read(logsProvider).tailing, isTrue);
      await change;
      expect(sse.queries.last, <String, String>{'severity': '3'});
    });
  });

  group('Telas', () {
    Map<String, dynamic> source({
      String key = 'host:rb-1',
      bool masked = false,
    }) => <String, dynamic>{
      'bindKey': key,
      'sourceIp': '172.17.0.1',
      'kind': 'unknown',
      'masked': masked,
      'messageCount': 3,
      'droppedCount': 3,
      'candidates': <Object>[],
    };

    ProviderContainer withDevices(FakeCoreApi api) {
      final container = coreContainer(api);
      container.read(monitorsProvider.notifier).state = container
          .read(monitorsProvider)
          .copyWith(
            devices: const <DeviceRefOption>[
              DeviceRefOption(id: 1, name: 'Borda'),
              DeviceRefOption(id: 2, name: 'Torre'),
            ],
          );
      return container;
    }

    testWidgets('vínculo recusado volta o seletor e diz o motivo', (
      tester,
    ) async {
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /logs/sources': (_) => <String, dynamic>{
          'data': <Object>[source(), source(key: '172.17.0.1', masked: true)],
          'unknownCount': 2,
          'metrics': <String, dynamic>{
            'received': 5000,
            'droppedRateLimit': 120,
          },
        },
        'POST /logs/sources/host%3Arb-1/bind': (_) =>
            const FakeFailure('Dispositivo não encontrado.', status: 404),
      });
      final container = withDevices(api);
      await pumpCore(
        tester,
        container,
        Consumer(
          builder: (context, ref, _) => TextButton(
            onPressed: () => showLogSourcesSheet(context, ref),
            child: const Text('abrir'),
          ),
        ),
        size: const Size(360, 1400),
      );
      await tester.tap(find.text('abrir'));
      await tester.pumpAndSettle();

      expect(find.textContaining('Mensagens perdidas'), findsOneWidget);
      // O gateway do Docker não oferece vínculo: a central o recusaria.
      expect(find.text('Vincular ao dispositivo'), findsOneWidget);
      expect(find.textContaining('bsd-syslog=yes'), findsOneWidget);

      await tester.tap(find.text('Sem vínculo'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Torre').last);
      await tester.pumpAndSettle();
      expect(find.text('Dispositivo não encontrado.'), findsOneWidget);
      expect(find.text('Sem vínculo'), findsOneWidget);
      expect(tester.takeException(), isNull);
    });

    testWidgets('trocar de equipamento não leva o MAC nem o login do outro', (
      tester,
    ) async {
      Map<String, dynamic>? sent;
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /logs/devices/1/provision-hints': (_) => <String, dynamic>{
          'macAddress': 'AA:AA:AA:AA:AA:AA',
          'layer2Reachable': true,
          'savedCredentials': <String>['ssh'],
        },
        'GET /logs/devices/2/provision-hints': (_) => <String, dynamic>{
          'layer2Reachable': true,
          'savedCredentials': <String>[],
        },
        'POST /logs/devices/2/provision': (c) {
          sent = c.body! as Map<String, dynamic>;
          return <String, dynamic>{'confirmed': false, 'transcript': 'ok'};
        },
        'GET /logs': (_) => _page(<int>[]),
        'GET /logs/sources': (_) => <String, dynamic>{'data': <Object>[]},
      });
      final container = withDevices(api);
      await pumpCore(
        tester,
        container,
        Consumer(
          builder: (context, ref, _) => TextButton(
            onPressed: () => showLogAutoProvisionSheet(context, ref),
            child: const Text('abrir'),
          ),
        ),
      );
      await tester.tap(find.text('abrir'));
      await tester.pumpAndSettle();
      expect(find.text('Usar credencial salva do equipamento'), findsOneWidget);

      await tester.tap(find.text('Borda'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Torre').last);
      await tester.pumpAndSettle();
      expect(find.text('Usar credencial salva do equipamento'), findsNothing);

      await tester.enterText(find.widgetWithText(TextField, 'Usuário'), 'adm');
      await tester.enterText(find.widgetWithText(TextField, 'Senha'), 'x');
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.text('Aplicar configuração'));
      await tester.tap(find.text('Aplicar configuração'));
      await tester.pumpAndSettle();

      expect(sent!['macAddress'], isNull);
      expect(sent!['savedCredential'], isNull);
      // Comando aceito sem log chegando não é sucesso.
      expect(find.textContaining('nenhum log chegou'), findsOneWidget);
    });

    testWidgets('operador não usa a credencial salva e vê o motivo', (
      tester,
    ) async {
      Map<String, dynamic>? sent;
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /logs/devices/1/provision-hints': (_) => <String, dynamic>{
          'savedCredentials': <String>['ssh'],
        },
        'POST /logs/devices/1/provision': (c) {
          sent = c.body! as Map<String, dynamic>;
          return <String, dynamic>{'confirmed': true, 'transcript': 'ok'};
        },
      });
      final container = withDevices(api);
      container.read(authProvider.notifier).state = const AuthState(
        token: 'jwt',
        user: AuthUser(id: 2, email: 'op@local', role: UserRole.operator),
      );
      await pumpCore(
        tester,
        container,
        Consumer(
          builder: (context, ref, _) => TextButton(
            onPressed: () => showLogAutoProvisionSheet(context, ref),
            child: const Text('abrir'),
          ),
        ),
      );
      await tester.tap(find.text('abrir'));
      await tester.pumpAndSettle();
      expect(find.text('Usar credencial salva do equipamento'), findsNothing);
      expect(
        find.textContaining('só o administrador pode usá-la'),
        findsOneWidget,
      );
      expect(find.textContaining('Lembrar este acesso'), findsNothing);

      await tester.enterText(find.widgetWithText(TextField, 'Usuário'), 'adm');
      await tester.enterText(find.widgetWithText(TextField, 'Senha'), 'x');
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.text('Aplicar configuração'));
      await tester.tap(find.text('Aplicar configuração'));
      await tester.pumpAndSettle();
      expect(sent!['savedCredential'], isNull);
      expect(sent!['username'], 'adm');
      expect(sent!['saveCredential'], isFalse);
    });

    testWidgets('a busca da auditoria vai ao servidor e volta com a tela', (
      tester,
    ) async {
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /audit-logs': (_) => <String, dynamic>{
          'data': <Object>[],
          'meta': <String, dynamic>{'total': 0},
        },
      });
      final container = coreContainer(api);
      await pumpCore(tester, container, const AuditPage());
      await tester.enterText(find.byType(TextField).first, 'maria');
      await tester.pump(const Duration(milliseconds: 100));
      expect(api.to('GET /audit-logs').last.query.containsKey('q'), isFalse);
      await tester.pumpAndSettle(const Duration(milliseconds: 400));
      expect(api.to('GET /audit-logs').last.query['q'], 'maria');

      // Sem `await`: o relógio do teste só anda no `pump`, e a resposta da API
      // falsa espera por ele.
      unawaited(
        container
            .read(auditProvider.notifier)
            .applyFilters(
              container.read(auditProvider).filters.copyWith(periodDays: 7),
            ),
      );
      await tester.pumpAndSettle();
      expect(api.to('GET /audit-logs').last.query['from'], isNotNull);

      await pumpCore(tester, container, const SizedBox());
      await pumpCore(tester, container, const AuditPage());
      expect(find.widgetWithText(TextField, 'maria'), findsOneWidget);
    });

    testWidgets('a tela de logs cabe em 360 px com erro, NAT e linhas', (
      tester,
    ) async {
      final api = FakeCoreApi(<String, Object? Function(FakeCall)>{
        'GET /logs': (_) => _page(<int>[2, 1], next: 'x'),
        'GET /logs/sources': (_) => <String, dynamic>{
          'data': <Object>[],
          'unknownCount': 2,
          'nat': <String, dynamic>{
            'unresolvedMaskedCount': 1,
            'gateways': <String>['172.17.0.1'],
          },
        },
      });
      final container = coreContainer(api);
      await pumpCore(
        tester,
        container,
        const LogsPage(),
        size: const Size(360, 1400),
      );
      expect(find.textContaining('172.17.0.1'), findsOneWidget);
      expect(find.textContaining('link down 2'), findsOneWidget);
      expect(tester.takeException(), isNull);
    });
  });
}
