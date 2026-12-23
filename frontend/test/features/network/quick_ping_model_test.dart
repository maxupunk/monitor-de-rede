import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/features/network/models/diagnostics_models.dart';

void main() {
  test('relatório do ping rápido lê os campos que a API envia', () {
    final report = QuickPingReport.fromJson(<String, dynamic>{
      'target': '10.0.0.2',
      'sent': 60,
      'samples': 60,
      'lossPct': 0,
      'small': <String, dynamic>{'minMs': 1.0, 'p50Ms': 1.4, 'p95Ms': 3.2},
      'large': null,
      'jitterMs': 0.2,
      'queueing': <String, dynamic>{'inflationMs': 2.2, 'level': 'moderado'},
      'capacity': <String, dynamic>{
        'lowMbps': 82.0,
        'highMbps': 170.0,
        'confidence': 'baixa',
      },
      'capacityNote': '',
      'verdict': 'ok',
    });
    expect(report.small!.p50Ms, 1.4);
    expect(report.small!.p95Ms, 3.2);
    expect(report.capacityLabel, '82–170 Mbps');
    expect(report.queueingLabel, 'Moderada');
  });
}
