import 'dart:typed_data';

import 'package:dio/dio.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';

class _Adapter implements HttpClientAdapter {
  _Adapter(this.respond);

  final ResponseBody Function(RequestOptions options) respond;
  RequestOptions? last;

  @override
  Future<ResponseBody> fetch(
    RequestOptions options,
    Stream<Uint8List>? requestStream,
    Future<void>? cancelFuture,
  ) async {
    last = options;
    return respond(options);
  }

  @override
  void close({bool force = false}) {}
}

ResponseBody _text(
  int status,
  String body, {
  String contentType = 'text/html',
  Map<String, List<String>> headers = const <String, List<String>>{},
}) => ResponseBody.fromString(
  body,
  status,
  headers: <String, List<String>>{
    Headers.contentTypeHeader: <String>[contentType],
    ...headers,
  },
);

ApiClient _client(
  _Adapter adapter, {
  bool isWeb = false,
  int Function()? sessionEpoch,
  String? Function()? token,
  void Function()? onUnauthorized,
  void Function(ClientFailure)? onNetworkFailure,
}) => ApiClient(
  baseUrlProvider: () => 'http://central.invalid/api',
  tokenProvider: token ?? () => 'jwt',
  onUnauthorized: onUnauthorized ?? () {},
  onNetworkFailure: onNetworkFailure,
  isWeb: isWeb,
  sessionEpoch: sessionEpoch,
  dio: Dio(BaseOptions(validateStatus: (_) => true))
    ..httpClientAdapter = adapter,
);

Future<Object> _errorOf(Future<Object?> Function() run) async {
  try {
    await run();
  } catch (err) {
    return err;
  }
  fail('esperava uma falha');
}

void main() {
  group('prazo de conexão', () {
    test(
      'na Web acompanha o prazo do pedido: um GET de 60 s não cai aos 15',
      () async {
        final adapter = _Adapter(
          (_) => _text(200, '{}', contentType: Headers.jsonContentType),
        );
        final client = _client(adapter, isWeb: true);

        await client.get<dynamic>('/a', timeout: const Duration(seconds: 60));
        expect(adapter.last!.connectTimeout, const Duration(seconds: 60));

        await client.get<dynamic>('/a');
        expect(adapter.last!.connectTimeout, const Duration(seconds: 15));

        await client.downloadBytes('/arquivo');
        expect(adapter.last!.connectTimeout, const Duration(minutes: 10));
      },
    );

    test('no Android continua sendo só a conexão', () async {
      final adapter = _Adapter(
        (_) => _text(200, '{}', contentType: Headers.jsonContentType),
      );
      await _client(
        adapter,
      ).get<dynamic>('/a', timeout: const Duration(seconds: 60));
      expect(adapter.last!.connectTimeout, const Duration(seconds: 15));
    });
  });

  group('resposta que não é da central', () {
    test('página de erro do proxy vira uma mensagem que orienta', () async {
      const html =
          '<html><head><title>502 Bad Gateway</title></head><body></body></html>';
      final client = _client(_Adapter((_) => _text(502, html)));

      final message = describeError(
        await _errorOf(() => client.get<dynamic>('/monitors')),
      );
      expect(message, isNot(contains('<')));
      expect(message, contains('HTTP 502'));
      expect(message, contains('tente de novo'));
    });

    test('texto pronto do proxy também', () async {
      final client = _client(
        _Adapter(
          (_) => _text(504, 'Gateway Timeout', contentType: 'text/plain'),
        ),
      );
      expect(
        describeError(await _errorOf(() => client.get<dynamic>('/monitors'))),
        contains('HTTP 504'),
      );
    });

    test('a mensagem da central num 502 continua valendo', () async {
      final client = _client(
        _Adapter(
          (_) => _text(
            502,
            '{"message":"O agente não respondeu."}',
            contentType: Headers.jsonContentType,
          ),
        ),
      );
      expect(
        describeError(await _errorOf(() => client.get<dynamic>('/monitors'))),
        'O agente não respondeu.',
      );
    });

    test('200 com HTML (portal de acesso) não mostra erro de parser', () async {
      final client = _client(
        _Adapter((_) => _text(200, '<html>Entre no Wi-Fi</html>')),
      );
      expect(
        describeError(
          await _errorOf(() => client.get<Map<String, dynamic>>('/monitors')),
        ),
        contains('não veio da central'),
      );
    });

    test('campo de erro com tipo inesperado não derruba a tela', () async {
      final client = _client(
        _Adapter(
          (_) => _text(
            400,
            '{"message":["a"],"error":"Pedido inválido","code":7}',
            contentType: Headers.jsonContentType,
          ),
        ),
      );
      expect(
        describeError(await _errorOf(() => client.get<dynamic>('/monitors'))),
        'Pedido inválido',
      );
    });
  });

  test('401 atrasado da sessão anterior não derruba a atual', () async {
    var token = 'antigo';
    var expired = 0;
    final adapter = _Adapter((_) {
      // Enquanto o pedido estava no ar, a pessoa entrou de novo.
      token = 'novo';
      return _text(
        401,
        '{"message":"Não autenticado"}',
        contentType: Headers.jsonContentType,
      );
    });
    final client = _client(
      adapter,
      token: () => token,
      onUnauthorized: () => expired++,
    );

    await _errorOf(() => client.get<dynamic>('/monitors'));
    expect(expired, 0);

    await _errorOf(() => client.get<dynamic>('/monitors'));
    expect(expired, 1);
  });

  test('resposta da sessão anterior não chega a quem entrou depois', () async {
    var epoch = 0;
    var changeSession = true;
    for (final status in <int>[200, 503]) {
      final client = _client(
        _Adapter((_) {
          if (changeSession) epoch++;
          return _text(status, '{}', contentType: Headers.jsonContentType);
        }),
        sessionEpoch: () => epoch,
      );
      var delivered = false;
      changeSession = true;
      client
          .get<dynamic>('/devices')
          .then<void>(
            (_) => delivered = true,
            onError: (Object _) => delivered = true,
          )
          .ignore();
      await Future<void>.delayed(const Duration(milliseconds: 30));
      expect(delivered, isFalse, reason: 'HTTP $status');
    }

    changeSession = false;
    final same = _client(
      _Adapter((_) => _text(200, '{}', contentType: Headers.jsonContentType)),
      sessionEpoch: () => epoch,
    );
    expect(await same.get<Map<String, dynamic>>('/devices'), isEmpty);
  });

  test('download que estoura o prazo diz isso e avisa a central', () async {
    final seen = <ClientFailure>[];
    final client = _client(
      _Adapter(
        (options) => throw DioException(
          requestOptions: options,
          type: DioExceptionType.receiveTimeout,
        ),
      ),
      onNetworkFailure: seen.add,
    );
    final err = await _errorOf(() => client.downloadBytes('/backup/export'));
    expect((err as NetworkException).timedOut, isTrue);
    expect(seen.single.path, '/backup/export');
  });

  test('nome do arquivo com acento vem do filename*', () {
    expect(
      filenameFromDisposition(
        "attachment; filename=\"c_pia.zip\"; filename*=UTF-8''c%C3%B3pia.zip",
      ),
      'cópia.zip',
    );
    expect(
      filenameFromDisposition('attachment; filename="a b.txt"'),
      'a b.txt',
    );
    expect(
      filenameFromDisposition(
        "attachment; filename=\"a.txt\"; filename*=UTF-8''%ZZ",
      ),
      'a.txt',
    );
    expect(filenameFromDisposition(null), isNull);
  });
}
