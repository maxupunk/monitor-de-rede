import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/utils/form_validators.dart';

void main() {
  group('FormValidators.dockerMemory', () {
    final validator = FormValidators.dockerMemory();

    test('aceita vazio e valores com unidade', () {
      for (final value in <String?>[null, '', ' ', '4g', '512M', '6m']) {
        expect(validator(value), isNull, reason: '$value');
      }
    });

    test('número sem unidade seria lido como bytes: pede a unidade', () {
      expect(validator('16'), contains('16g'));
      expect(validator('2048'), contains('2048m'));
      expect(validator('16k'), contains('Muito baixo'));
    });

    test('recusa texto e respeita o teto', () {
      expect(validator('quatro'), isNotNull);
      final capped = FormValidators.dockerMemory(
        maxBytes: FormValidators.parseDockerMemoryBytes('4g'),
        maxMessage: 'teto',
      );
      expect(capped('8g'), 'teto');
      expect(capped('4096m'), isNull);
    });
  });

  test('e-mail de domínio sem ponto vale, como na API', () {
    final email = FormValidators.email();
    expect(email('admin@localhost'), isNull);
    expect(email('ana@empresa.com.br'), isNull);
    expect(email('ana'), isNotNull);
    expect(email('ana@'), isNotNull);
    expect(email('ana maria@x'), isNotNull);
  });
}
