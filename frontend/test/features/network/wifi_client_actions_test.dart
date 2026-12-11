import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/network/models/wifi_models.dart';
import 'package:netmonitor_app/features/network/providers/wifi_provider.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_station_action_sheets.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_station_logic.dart';
import 'package:netmonitor_app/features/network/widgets/wifi/wifi_station_sheets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// API que registra cada chamada e responde como a central.
class _RecordingApi extends ApiClient {
  _RecordingApi()
    : super(
        baseUrlProvider: () => 'http://central.invalid/api',
        tokenProvider: () => null,
        onUnauthorized: () {},
      );

  final List<String> calls = <String>[];
  final List<Object?> bodies = <Object?>[];

  @override
  Future<T> get<T>(
    String path, {
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    dynamic cancelToken,
  }) async {
    calls.add('GET $path');
    return <dynamic>[] as T;
  }

  @override
  Future<T> post<T>(
    String path, {
    Object? data,
    Map<String, dynamic>? queryParameters,
    Duration? timeout,
    dynamic cancelToken,
  }) async {
    calls.add('POST $path');
    bodies.add(data);
    if (path == '/wifi/calibrations') {
      return <String, dynamic>{
            'mac': 'aa:bb:cc:dd:ee:77',
            'band': '5g',
            'offsetDb': 18.5,
            'deviceId': 1,
            'meters': 3,
            'calibratedAt': '2026-12-10T12:00:00Z',
          }
          as T;
    }
    return <String, dynamic>{
          'message': 'Pedido de troca enviado ao aparelho (802.11v).',
          'method': 'btm',
        }
        as T;
  }
}

class _AuthAs extends AuthNotifier {
  _AuthAs(this.role);

  final UserRole role;

  @override
  AuthState build() => AuthState(
    token: 'jwt',
    initialized: true,
    user: AuthUser(id: 1, email: 'u@netmonitor.local', role: role),
  );
}

Map<String, dynamic> _station({
  String mac = 'aa:bb:cc:dd:ee:77',
  String ssid = 'Casa',
  String band = '5g',
  int signal = -84,
  String health = 'critical',
  bool operatorCalibrated = false,
}) => <String, dynamic>{
  'mac': mac,
  'hostname': 'Galaxy-A54',
  'ssid': ssid,
  'bssid': '70:fe:ed:55:00:01',
  'band': band,
  'channel': 36,
  'channelWidthMhz': 80,
  'signalDbm': signal,
  'signalGrade': 'poor',
  'health': health,
  'linkScore': 0.3,
  'mcs': 9,
  'txPhy': 'vht',
  'distance': <String, dynamic>{
    'meters': 12.4,
    'minM': 5,
    'maxM': 14,
    'calibrated': true,
    'environment': 'office',
    'confidence': operatorCalibrated ? 'high' : 'medium',
    'operatorCalibrated': operatorCalibrated,
    'downlinkCapM': 13.9,
    'basis': <String>[
      'Sinal de -84 dBm que o aparelho manda ao AP, em escritório ou casa.',
      'O AP manda para ele em MCS 9 (Wi-Fi 5), o que só funciona até ~15 m.',
    ],
  },
};

Map<String, dynamic> _snapshot(
  int id,
  String name, {
  List<Map<String, dynamic>> stations = const <Map<String, dynamic>>[],
  List<Map<String, dynamic>> networks = const <Map<String, dynamic>>[],
  bool canSteer = true,
}) => <String, dynamic>{
  'deviceId': id,
  'deviceName': name,
  'status': 'ok',
  'stations': stations,
  'networks': networks,
  'canPing': true,
  'canSteer': canSteer,
  'canDisconnect': true,
};

Map<String, dynamic> _network(
  String ssid,
  String band,
  int channel, [
  String bssid = '70:fe:ed:55:00:02',
]) => <String, dynamic>{
  'ssid': ssid,
  'bssid': bssid,
  'band': band,
  'channel': channel,
};

List<WifiDeviceSnapshotModel> _parse(List<Map<String, dynamic>> raw) => raw
    .map(WifiDeviceSnapshotModel.tryFromJson)
    .whereType<WifiDeviceSnapshotModel>()
    .toList();

WifiStationRow _rowOf(WifiDeviceSnapshotModel snapshot) => WifiStationRow(
  deviceId: snapshot.deviceId,
  deviceName: snapshot.deviceName,
  canPing: snapshot.canPing,
  canSteer: snapshot.canSteer,
  canDisconnect: snapshot.canDisconnect,
  station: snapshot.stations.single,
);

Widget _host(Widget child, {required _RecordingApi api, UserRole? role}) =>
    ProviderScope(
      overrides: <Override>[
        authProvider.overrideWith(() => _AuthAs(role ?? UserRole.operator)),
        apiClientProvider.overrideWithValue(api),
      ],
      child: MaterialApp(
        theme: AppTheme.light(),
        home: Scaffold(body: SingleChildScrollView(child: child)),
      ),
    );

void main() {
  group('Modelos Wi-Fi: distância, redes e capacidades', () {
    test('a distância traz confiança, calibração, teto e o porquê', () {
      final station = WifiStationModel.fromJson(_station());
      final distance = station.distance!;
      expect(distance.confidence, 'medium');
      expect(distance.operatorCalibrated, isFalse);
      expect(distance.downlinkCapM, 13.9);
      expect(distance.basis, hasLength(2));
      expect(station.mcs, 9);
      expect(station.txPhy, 'vht');
    });

    test('snapshot sem os campos novos continua valendo (servidor antigo)', () {
      final antigo = WifiDeviceSnapshotModel.tryFromJson(<String, dynamic>{
        'deviceId': 3,
        'deviceName': 'AP',
        'stations': <dynamic>[],
      })!;
      expect(antigo.canSteer, isFalse);
      expect(antigo.canDisconnect, isFalse);
      expect(antigo.networks, isEmpty);
      final distancia = WifiDistanceModel.tryFromJson(<String, dynamic>{
        'meters': 4,
      })!;
      expect(distancia.confidence, 'medium');
      expect(distancia.basis, isEmpty);
    });

    test('rede sem SSID é descartada', () {
      final snapshot = WifiDeviceSnapshotModel.tryFromJson(
        _snapshot(
          1,
          'AP',
          networks: <Map<String, dynamic>>[
            _network('Casa', '5g', 36),
            <String, dynamic>{'ssid': ' ', 'band': '2g'},
          ],
        ),
      )!;
      expect(snapshot.networks.map((n) => n.ssid), <String>['Casa']);
    });
  });

  group('Lógica da Central: destinos, SSIDs e linha ao vivo', () {
    final snapshots = _parse(<Map<String, dynamic>>[
      _snapshot(1, 'Sala', stations: <Map<String, dynamic>>[_station()]),
      _snapshot(
        2,
        'Terraço',
        networks: <Map<String, dynamic>>[_network('Casa', '2g', 6)],
      ),
      _snapshot(
        3,
        'Cozinha',
        stations: <Map<String, dynamic>>[
          _station(mac: 'aa:bb:cc:dd:ee:01', ssid: 'Casa', health: 'healthy'),
        ],
        networks: <Map<String, dynamic>>[
          _network('Visitas', '5g', 44, '70:fe:ed:55:00:09'),
          _network('Casa', '5g', 40),
        ],
      ),
      _snapshot(
        4,
        'Garagem',
        networks: <Map<String, dynamic>>[_network('Garagem', '2g', 1)],
      ),
    ]);
    final row = _rowOf(snapshots.first);

    test('destinos: outros APs com a mesma rede, mesma banda primeiro', () {
      final targets = wifiSteerTargets(snapshots, row);
      expect(targets.map((t) => t.deviceName), <String>['Cozinha', 'Terraço']);
      expect(targets.first.sameBand, isTrue);
      expect(targets.first.network.channel, 40);
      expect(targets.last.sameBand, isFalse);
    });

    test('sem SSID não há destino', () {
      final semRede = WifiStationRow(
        deviceId: 1,
        deviceName: 'Sala',
        canPing: false,
        station: WifiStationModel.fromJson(_station()..remove('ssid')),
      );
      expect(wifiSteerTargets(snapshots, semRede), isEmpty);
    });

    test('resumo por SSID conta aparelhos, atenção e APs', () {
      final rows = <WifiStationRow>[
        for (final snapshot in snapshots)
          for (final station in snapshot.stations)
            WifiStationRow(
              deviceId: snapshot.deviceId,
              deviceName: snapshot.deviceName,
              canPing: false,
              station: station,
            ),
      ];
      final summaries = wifiSsidSummaries(rows);
      expect(summaries.single.ssid, 'Casa');
      expect(summaries.single.clients, 2);
      expect(summaries.single.attention, 1);
      expect(summaries.single.apCount, 2);
    });

    test('a linha ao vivo segue o MAC entre APs', () {
      final moved = WifiStationRow(
        deviceId: 3,
        deviceName: 'Cozinha',
        canPing: false,
        station: row.station,
      );
      expect(wifiLiveRow(<WifiStationRow>[moved], 'AA:BB:CC:DD:EE:77'), moved);
      expect(wifiLiveRow(<WifiStationRow>[], row.station.mac), isNull);
    });

    test('taxa do AP e entrada da calibração', () {
      expect(wifiDownlinkLabel(row.station), 'MCS 9 · Wi-Fi 5');
      expect(parseUserDecimal('3,5'), 3.5);
      expect(validateCalibrationMeters('3,5'), isNull);
      expect(validateCalibrationMeters(''), isNotNull);
      expect(validateCalibrationMeters('0,2'), isNotNull);
      expect(validateCalibrationMeters('500'), isNotNull);
    });
  });

  group('Ações no aparelho pelo provider', () {
    test(
      'trocar, desconectar e calibrar enviam o que a central espera',
      () async {
        final api = _RecordingApi();
        final container = ProviderContainer(
          overrides: <Override>[apiClientProvider.overrideWithValue(api)],
        );
        addTearDown(container.dispose);
        final notifier = container.read(wifiClientsProvider.notifier);
        notifier.applySnapshot(
          _snapshot(1, 'Sala', stations: <Map<String, dynamic>>[_station()]),
        );
        final row = container.read(wifiClientsProvider).rows.single;
        expect(
          row.canSteer,
          isTrue,
          reason: 'a capacidade do AP chega à linha',
        );

        final steer = await notifier.steer(
          row: row,
          targetDeviceId: 3,
          force: true,
        );
        expect(steer.value?.method, 'btm');
        expect(api.bodies.last, <String, dynamic>{
          'deviceId': 1,
          'mac': 'aa:bb:cc:dd:ee:77',
          'targetDeviceId': 3,
          'force': true,
        });

        await notifier.disconnect(row: row, banS: 300);
        expect(api.calls.last, 'POST /wifi/disconnect');
        expect((api.bodies.last! as Map)['banS'], 300);

        final calibration = await notifier.calibrate(row: row, meters: 3);
        expect(calibration.value?.offsetDb, 18.5);
        expect(api.calls.last, 'POST /wifi/calibrations');
        expect(
          api.calls.where((c) => c.startsWith('GET')),
          isEmpty,
          reason: 'o resultado chega pelo SSE, sem consulta',
        );
      },
    );
  });

  group('Painel do aparelho', () {
    Future<_RecordingApi> pumpInspector(
      WidgetTester tester, {
      required List<Map<String, dynamic>> snapshots,
      UserRole role = UserRole.operator,
    }) async {
      final api = _RecordingApi();
      late WidgetRef captured;
      await tester.pumpWidget(
        _host(
          Consumer(
            builder: (context, ref, _) {
              captured = ref;
              final rows = ref.watch(wifiClientsProvider).rows;
              final row = rows
                  .where((r) => r.station.mac == 'aa:bb:cc:dd:ee:77')
                  .firstOrNull;
              return row == null
                  ? const SizedBox.shrink()
                  : WifiStationInspector(initial: row);
            },
          ),
          api: api,
          role: role,
        ),
      );
      for (final snapshot in snapshots) {
        captured.read(wifiClientsProvider.notifier).applySnapshot(snapshot);
      }
      await tester.pumpAndSettle();
      return api;
    }

    testWidgets('mostra a rede, a confiança e o porquê da distância', (
      tester,
    ) async {
      await pumpInspector(
        tester,
        snapshots: <Map<String, dynamic>>[
          _snapshot(1, 'Sala', stations: <Map<String, dynamic>>[_station()]),
        ],
      );
      expect(find.text('Casa'), findsOneWidget);
      expect(find.text('5 GHz'), findsOneWidget);
      expect(find.text('Confiança média'), findsOneWidget);
      expect(find.textContaining('MCS 9 (Wi-Fi 5)'), findsOneWidget);
      expect(find.text('Calibrar com a distância real'), findsOneWidget);
      // Sem outro AP com a mesma rede, a troca fica indisponível e explicada.
      final trocar = tester.widget<ButtonStyleButton>(
        find.ancestor(
          of: find.text('Trocar de AP'),
          matching: find.byWidgetPredicate((w) => w is ButtonStyleButton),
        ),
      );
      expect(trocar.onPressed, isNull);
      expect(
        find.textContaining('precisa estar no ar em outro AP'),
        findsOneWidget,
      );
    });

    testWidgets('visualizador vê a distância mas não age nem calibra', (
      tester,
    ) async {
      await pumpInspector(
        tester,
        role: UserRole.viewer,
        snapshots: <Map<String, dynamic>>[
          _snapshot(1, 'Sala', stations: <Map<String, dynamic>>[_station()]),
        ],
      );
      expect(find.text('Confiança média'), findsOneWidget);
      expect(find.text('Trocar de AP'), findsNothing);
      expect(find.text('Desconectar'), findsNothing);
      expect(find.text('Calibrar com a distância real'), findsNothing);
    });

    testWidgets('troca de AP: escolhe o destino, força e envia', (
      tester,
    ) async {
      final api = await pumpInspector(
        tester,
        snapshots: <Map<String, dynamic>>[
          _snapshot(1, 'Sala', stations: <Map<String, dynamic>>[_station()]),
          _snapshot(
            3,
            'Cozinha',
            networks: <Map<String, dynamic>>[_network('Casa', '5g', 40)],
          ),
        ],
      );
      await tester.tap(find.text('Trocar de AP'));
      await tester.pumpAndSettle();
      expect(find.text('Cozinha'), findsOneWidget);
      expect(find.text('Mesma banda'), findsOneWidget);
      await tester.tap(find.text('Forçar se ele ignorar o pedido'));
      await tester.pump();
      await tester.ensureVisible(find.text('Pedir troca'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Pedir troca'));
      await tester.pumpAndSettle();
      expect(api.calls, contains('POST /wifi/steer'));
      expect((api.bodies.last! as Map)['targetDeviceId'], 3);
      expect((api.bodies.last! as Map)['force'], isTrue);
      expect(find.textContaining('Pedido de troca enviado'), findsOneWidget);
    });

    testWidgets('o painel acompanha o aparelho quando ele troca de AP', (
      tester,
    ) async {
      final api = _RecordingApi();
      final initial = _rowOf(
        _parse(<Map<String, dynamic>>[
          _snapshot(1, 'Sala', stations: <Map<String, dynamic>>[_station()]),
        ]).single,
      );
      late WidgetRef captured;
      await tester.pumpWidget(
        _host(
          Consumer(
            builder: (context, ref, _) {
              captured = ref;
              return WifiStationInspector(initial: initial);
            },
          ),
          api: api,
        ),
      );
      final notifier = captured.read(wifiClientsProvider.notifier);
      notifier.applySnapshot(_snapshot(1, 'Sala'));
      notifier.applySnapshot(
        _snapshot(3, 'Cozinha', stations: <Map<String, dynamic>>[_station()]),
      );
      await tester.pumpAndSettle();
      expect(
        find.textContaining('Trocou de AP: agora em Cozinha'),
        findsOneWidget,
      );
      expect(api.calls.where((c) => c.startsWith('GET')), isEmpty);
    });
  });
}
