import 'dart:async';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/network/sse_transport_io.dart';

void main() {
  test('conexão que emudeceu é tratada como queda', () async {
    final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    addTearDown(() => server.close(force: true));
    server.listen((request) {
      request.response
        ..headers.contentType = ContentType('text', 'event-stream')
        ..bufferOutput = false
        ..write('data: {"type":"stream:connected"}\n\n');
      // Nem fecha nem manda o sinal de vida: a rede sumiu no meio.
    });

    final failed = Completer<Object>();
    final messages = <String>[];
    final transport = IoSseTransport(
      idleTimeout: const Duration(milliseconds: 300),
    );
    addTearDown(transport.close);
    transport.connect(
      url: Uri.parse('http://127.0.0.1:${server.port}/'),
      onOpen: () {},
      onMessage: messages.add,
      onError: failed.complete,
    );

    expect(
      await failed.future.timeout(const Duration(seconds: 5)),
      isA<TimeoutException>(),
    );
    expect(messages, hasLength(1));
  });

  test('servidor que aceita e nunca responde também é queda', () async {
    final server = await ServerSocket.bind(InternetAddress.loopbackIPv4, 0);
    addTearDown(server.close);
    final sockets = <Socket>[];
    server.listen(sockets.add);
    addTearDown(() {
      for (final socket in sockets) {
        socket.destroy();
      }
    });

    final failed = Completer<Object>();
    final transport = IoSseTransport(
      idleTimeout: const Duration(milliseconds: 300),
    );
    addTearDown(transport.close);
    transport.connect(
      url: Uri.parse('http://127.0.0.1:${server.port}/'),
      onOpen: () {},
      onMessage: (_) {},
      onError: failed.complete,
    );

    expect(
      await failed.future.timeout(const Duration(seconds: 5)),
      isA<TimeoutException>(),
    );
  });
}
