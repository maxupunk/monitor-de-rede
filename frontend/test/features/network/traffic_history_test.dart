import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/network/widgets/network_dashboard_widgets.dart';
import 'package:netmonitor_app/features/vpn/data/vpn_repository.dart';

import 'support/fake_api.dart';

Map<String, dynamic> _metric(
  String name,
  double value, {
  String? port,
  String at = '2026-12-22T10:00:00Z',
}) => <String, dynamic>{
  'id': 1,
  'deviceId': 1,
  'interfaceName': port,
  'metricName': name,
  'metricValue': value,
  'createdAt': '22/12/2026 10:00:00',
  'recordedAt': at,
};

void main() {
  testWidgets('banda: a leitura atual é a mais nova, e de uma porta só', (
    tester,
  ) async {
    final api = FakeApi(<String, FakeHandler>{
      // A central manda a mais nova primeiro.
      'GET /devices/1/metrics': (_) => <Object>[
        _metric('inBps', 9000000, port: 'ether1'),
        _metric('inBps', 7000000, port: 'ether2'),
        _metric('inBps', 1000000, port: 'ether1'),
      ],
    });
    await pumpWithApi(
      tester,
      api,
      const EtherBandwidthWidget(config: <String, dynamic>{'deviceId': 1}),
      size: const Size(900, 700),
    );
    await tester.pumpAndSettle();
    expect(find.text('ether1'), findsOneWidget);
    expect(find.textContaining('RX 9'), findsOneWidget);
  });

  test('VPN: o histórico lê o valor e a data que a API manda', () async {
    final api = FakeApi(<String, FakeHandler>{
      'GET /devices/1/metrics': (_) => <Object>[
        _metric('vpn_rx_bps', 20, at: '2026-12-22T10:01:00Z'),
        _metric('vpn_rx_bps', 10),
      ],
    });
    final container = ProviderContainer(overrides: [api.apiOverride]);
    addTearDown(container.dispose);
    final samples = await VpnRepository(
      container.read(apiClientProvider),
    ).fetchDeviceVpnMetrics(1);
    expect(samples.map((s) => s.value), <double>[10, 20]);
    expect(api.calls.single.query['name'], 'vpn_rx_bps,vpn_tx_bps');
  });
}
