import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/features/core/models/admin_models.dart';
import 'package:netmonitor_app/features/servers/models/database_models.dart';

void main() {
  test('endereço que não respondeu leva o motivo enviado pela API', () {
    final attempt = AddressAttempt.fromJson(<String, dynamic>{
      'address': <String, dynamic>{'host': '172.18.0.2', 'port': 5432},
      'reachable': false,
      'message': 'tempo esgotado',
    });
    expect(attempt.ok, isFalse);
    expect(attempt.summary, '172.18.0.2:5432: tempo esgotado');
  });

  test('contagem usa o nome legível e cai no nome da tabela', () {
    BackupTableCount parse(Map<String, dynamic> extra) =>
        BackupTableCount.fromJson(<String, dynamic>{
          'table': 'devices',
          'rows': 3,
          ...extra,
        });
    expect(
      parse(<String, dynamic>{'label': 'Dispositivos'}).label,
      'Dispositivos',
    );
    expect(parse(const <String, dynamic>{}).label, 'devices');
  });
}
