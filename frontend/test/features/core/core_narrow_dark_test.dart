import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/core/presentation/alerts/alerts_page.dart';
import 'package:netmonitor_app/features/core/presentation/dashboard/core_dashboard_widgets.dart';
import 'package:netmonitor_app/features/core/presentation/device_tabs/device_core_tabs.dart';
import 'package:netmonitor_app/features/core/presentation/events/events_page.dart';
import 'package:netmonitor_app/features/core/presentation/maintenance/maintenance_windows_page.dart';
import 'package:netmonitor_app/features/core/presentation/monitors/monitors_page.dart';
import 'package:netmonitor_app/features/core/providers/alerts_provider.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/features/network/pages/probes_page.dart';

import 'support/fake_core_api.dart';

const String _long =
    'Enlace de rádio da filial do interior com nome bem comprido mesmo';

/// As telas do Núcleo em 360 px, claro e escuro, com nomes longos: nada pode
/// estourar a largura.
void main() {
  FakeCoreApi api() => FakeCoreApi(<String, Object? Function(FakeCall)>{
    'GET /monitors': (_) => <Object>[
      for (final (i, status) in <String>['down', 'up', 'unknown'].indexed)
        <String, dynamic>{
          'id': i + 1,
          'deviceId': 2,
          'name': '$_long $i',
          'type': 'http',
          'target': 'https://exemplo.interno/caminho/bem/comprido/de/saude',
          'status': status,
          'enabled': true,
          'intervalSeconds': 60,
          'lastLatencyMs': 1234.5,
        },
    ],
    'GET /devices': (_) => <Object>[
      <String, dynamic>{'id': 2, 'name': _long, 'status': 'online'},
    ],
    'GET /sites': (_) => <Object>[
      <String, dynamic>{'id': 4, 'name': _long},
    ],
    'GET /probes': (_) => <Object>[
      <String, dynamic>{
        'id': 1,
        'name': _long,
        'status': 'busy',
        'version': '2.4.0',
      },
    ],
    'GET /alerts': (_) => <Object>[
      <String, dynamic>{
        'id': 1,
        'monitorId': 1,
        'status': 'active',
        'severity': 'critical',
        'title': _long,
        'message': '$_long $_long',
        'createdAt': '2026-12-01T10:00:00Z',
      },
    ],
    'GET /alert-rules': (_) => <Object>[
      <String, dynamic>{
        'id': 3,
        'name': _long,
        'type': 'monitor_status',
        'monitorId': 1,
        'severity': 'critical',
        'durationSeconds': 60,
        'isEnabled': true,
        'condition': <String, dynamic>{
          'field': 'status',
          'operator': 'eq',
          'value': 'down',
        },
      },
    ],
    'GET /alerts/instability': (_) => <Object>[
      <String, dynamic>{
        'scopeKey': 'monitor:1',
        'oscillations': 14,
        'episodes': 7,
        'flapping': true,
      },
    ],
    'GET /events/hourly-distribution': (_) => <Object>[
      for (var h = 0; h < 24; h++)
        <String, dynamic>{
          'label': '00:00',
          'timestamp': DateTime.utc(2026, 12, 1, h).toIso8601String(),
          'total': h,
        },
    ],
    'GET /maintenance-windows': (_) => <Object>[
      <String, dynamic>{
        'id': 1,
        'siteId': 4,
        'name': _long,
        'startsAt': '2026-12-01T10:00:00Z',
        'endsAt': '2126-12-01T12:00:00Z',
      },
    ],
  });

  final pages = <String, Widget Function()>{
    'monitores': () => const MonitorsPage(),
    'alertas': () => const AlertsPage(),
    'eventos': () => const EventsPage(),
    'manutenção': () => const MaintenanceWindowsPage(),
    'sondas': () => const ProbesPage(),
    'aba monitores': () =>
        Builder(builder: (c) => buildCoreDeviceDetailTabs()[0].builder(c, 2)),
    'aba regras': () =>
        Builder(builder: (c) => buildCoreDeviceDetailTabs()[1].builder(c, 2)),
    'cards do dashboard': () => const SingleChildScrollView(
      child: Column(
        children: <Widget>[
          StatCardsWidget(),
          HealthGaugeWidget(),
          ActiveAlertsWidget(),
          NetworkMonitorsWidget(),
          UnstableTargetsWidget(),
          EventDistributionWidget(config: <String, dynamic>{}),
          BinaryStatusWidget(config: <String, dynamic>{'monitorId': 1}),
        ],
      ),
    ),
  };

  for (final MapEntry(key: name, value: build) in pages.entries) {
    for (final dark in <bool>[false, true]) {
      testWidgets('$name em 360 px, ${dark ? 'escuro' : 'claro'}', (
        tester,
      ) async {
        final container = coreContainer(api());
        container.read(monitorsProvider.notifier).fetchMonitors();
        container.read(monitorsProvider.notifier).fetchReferenceCatalogs();
        container.read(alertsProvider.notifier).fetchActiveAlerts();
        await pumpCore(
          tester,
          container,
          build(),
          size: const Size(360, 780),
          dark: dark,
        );
        expect(tester.takeException(), isNull);
      });
    }
  }
}
