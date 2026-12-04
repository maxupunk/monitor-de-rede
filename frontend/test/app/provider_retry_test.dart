import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/utils/provider_retry.dart';

void main() {
  test('provider que falha não é repetido sozinho', () async {
    var calls = 0;
    final failing = FutureProvider.autoDispose<int>((ref) async {
      calls++;
      throw Exception('falhou');
    });
    final container = ProviderContainer(retry: noProviderRetry);
    addTearDown(container.dispose);
    final sub = container.listen(failing, (_, _) {});
    addTearDown(sub.close);

    // A espera padrão do Riverpod começa em 200 ms e dobra a cada tentativa.
    await Future<void>.delayed(const Duration(seconds: 1));

    expect(calls, 1);
    expect(container.read(failing).hasError, isTrue);
  });
}
