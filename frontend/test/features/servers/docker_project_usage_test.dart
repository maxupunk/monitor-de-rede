import 'dart:async';

import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/features/servers/models/docker_models.dart';
import 'package:netmonitor_app/features/servers/pages/docker_containers_page.dart';
import 'package:netmonitor_app/features/servers/pages/docker_layout_page.dart';
import 'package:netmonitor_app/features/servers/providers/docker_provider.dart';
import 'package:netmonitor_app/features/servers/utils/docker_project_usage.dart';
import 'package:netmonitor_app/features/servers/utils/stacked_usage.dart';
import 'package:netmonitor_app/features/servers/widgets/project_usage_dialog.dart';
import 'package:netmonitor_app/features/servers/widgets/resource_usage_bar.dart';
import 'package:netmonitor_app/features/servers/widgets/stacked_container_usage_chart.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

const String _hostKey = 'agent-7';
const int _mib = 1024 * 1024;
const int _gib = 1024 * 1024 * 1024;

final ApiClient _unusedApi = ApiClient(
  baseUrlProvider: () => 'http://central.invalid/api',
  tokenProvider: () => null,
  onUnauthorized: () {},
);

DockerContainerSummary _makeContainer({
  required String id,
  required String name,
  String? project = 'sgcv4',
  String state = 'running',
  String image = 'sgc:latest',
  List<DockerPortBinding> ports = const <DockerPortBinding>[],
}) {
  return DockerContainerSummary(
    id: id,
    names: <String>['/$name'],
    image: image,
    imageId: 'sha256:$id',
    state: state,
    status: state == 'running' ? 'Up 2h' : 'Exited (0)',
    labels: project != null
        ? <String, String>{'com.docker.compose.project': project}
        : const <String, String>{},
    ports: ports,
    created: 1700000000,
    projectName: project,
    protected: false,
  );
}

DockerContainerMetrics _makeMetric({
  required String id,
  required String name,
  String? project = 'sgcv4',
  required double cpu,
  required int memBytes,
  int memLimitBytes = 2 * _gib,
  int rxBytes = 0,
  int txBytes = 0,
}) {
  final pct = memLimitBytes > 0 ? (memBytes / memLimitBytes) * 100.0 : 0.0;
  return DockerContainerMetrics(
    containerId: id,
    containerName: name,
    projectName: project,
    imageName: 'sgc:latest',
    status: 'running',
    cpu: DockerCpuMetrics(usagePercent: cpu),
    memory: DockerMemoryMetrics(
      usageBytes: memBytes,
      limitBytes: memLimitBytes,
      usagePercent: pct,
    ),
    network: DockerNetworkMetrics(
      receivedBytes: rxBytes,
      transmittedBytes: txBytes,
    ),
    blockIo: const DockerIoMetrics(readBytes: 0, writeBytes: 0),
  );
}

class _AdminAuthNotifier extends AuthNotifier {
  @override
  AuthState build() => const AuthState(
    token: 'jwt',
    initialized: true,
    user: AuthUser(
      id: 1,
      email: 'admin@netmonitor.local',
      role: UserRole.admin,
    ),
  );
}

class _RecordingHistoryDockerApi extends DockerHostApi {
  _RecordingHistoryDockerApi(this._responses) : super(_unusedApi, _hostKey);

  final Map<String, List<ContainerHistoryPoint>> _responses;
  final List<String> calls = <String>[];

  @override
  Future<ContainerHistoryResponse> containerHistory(
    String containerName,
    String range,
  ) async {
    calls.add('history:$containerName:$range');
    return ContainerHistoryResponse(
      hostKey: _hostKey,
      containerName: containerName,
      range: range,
      stepMinutes: 5,
      points: _responses[containerName] ?? const <ContainerHistoryPoint>[],
    );
  }
}

class _ControllableHistoryDockerApi extends DockerHostApi {
  _ControllableHistoryDockerApi() : super(_unusedApi, _hostKey);

  final Map<String, Completer<ContainerHistoryResponse>> pending =
      <String, Completer<ContainerHistoryResponse>>{};

  @override
  Future<ContainerHistoryResponse> containerHistory(
    String containerName,
    String range,
  ) {
    final key = '$containerName:$range';
    return pending
        .putIfAbsent(key, () => Completer<ContainerHistoryResponse>())
        .future;
  }
}

class _SeededProjectDockerNotifier extends DockerNotifier {
  _SeededProjectDockerNotifier({required this.api, required this.seed});

  final DockerHostApi api;
  final DockerState seed;

  @override
  DockerState build() => seed;

  @override
  DockerHostApi apiFor([String? hostKey]) => api;
}

DockerState _buildSeededState() {
  final apiContainer = _makeContainer(
    id: 'sgc-api-0001',
    name: 'sgc-api',
    project: 'sgcv4',
    ports: const <DockerPortBinding>[
      DockerPortBinding(privatePort: 3333, type: 'tcp'),
    ],
  );
  final dbContainer = _makeContainer(
    id: 'sgc-db-0002',
    name: 'sgc-postgres',
    project: 'sgcv4',
  );
  final otherContainer = _makeContainer(
    id: 'other-web-0003',
    name: 'other-nginx',
    project: 'outro',
  );

  final metrics = DockerMetricsResponse(
    dockerAvailable: true,
    collectedAt: '2026-12-21T10:00:10Z',
    containers: <DockerContainerMetrics>[
      _makeMetric(
        id: 'sgc-api-0001',
        name: 'sgc-api',
        project: 'sgcv4',
        cpu: 15.0,
        memBytes: 730 * _mib,
        memLimitBytes: 2 * _gib,
        rxBytes: 1260000000,
        txBytes: 1100000000,
      ),
      _makeMetric(
        id: 'sgc-db-0002',
        name: 'sgc-postgres',
        project: 'sgcv4',
        cpu: 5.0,
        memBytes: 512 * _mib,
        memLimitBytes: 4 * _gib,
        rxBytes: 300000000,
        txBytes: 200000000,
      ),
      _makeMetric(
        id: 'other-web-0003',
        name: 'other-nginx',
        project: 'outro',
        cpu: 40.0,
        memBytes: 1024 * _mib,
        memLimitBytes: 4 * _gib,
        rxBytes: 900000000,
        txBytes: 800000000,
      ),
    ],
  );

  const history = <DockerAggregateSample>[
    DockerAggregateSample(
      recordedAt: '2026-12-21T10:00:00Z',
      cpuPercent: 52.0,
      memoryPercent: 25.0,
      memoryUsageBytes: 2200 * _mib,
      networkReceivedBytes: 2400000000,
      networkTransmittedBytes: 2000000000,
      cpuByContainer: <String, double>{
        'sgc-api-0001': 10.0,
        'sgc-db-0002': 4.0,
        'other-web-0003': 38.0,
      },
      memoryByContainer: <String, int>{
        'sgc-api-0001': 700 * _mib,
        'sgc-db-0002': 500 * _mib,
        'other-web-0003': 1000 * _mib,
      },
      networkRxByContainer: <String, int>{
        'sgc-api-0001': 1259000000,
        'sgc-db-0002': 299500000,
        'other-web-0003': 899000000,
      },
      networkTxByContainer: <String, int>{
        'sgc-api-0001': 1099000000,
        'sgc-db-0002': 199800000,
        'other-web-0003': 799000000,
      },
      containerNames: <String, String>{
        'sgc-api-0001': 'sgc-api',
        'sgc-db-0002': 'sgc-postgres',
        'other-web-0003': 'other-nginx',
      },
    ),
    DockerAggregateSample(
      recordedAt: '2026-12-21T10:00:10Z',
      cpuPercent: 60.0,
      memoryPercent: 27.0,
      memoryUsageBytes: 2266 * _mib,
      networkReceivedBytes: 2460000000,
      networkTransmittedBytes: 2100000000,
      cpuByContainer: <String, double>{
        'sgc-api-0001': 15.0,
        'sgc-db-0002': 5.0,
        'other-web-0003': 40.0,
      },
      memoryByContainer: <String, int>{
        'sgc-api-0001': 730 * _mib,
        'sgc-db-0002': 512 * _mib,
        'other-web-0003': 1024 * _mib,
      },
      networkRxByContainer: <String, int>{
        'sgc-api-0001': 1260000000,
        'sgc-db-0002': 300000000,
        'other-web-0003': 900000000,
      },
      networkTxByContainer: <String, int>{
        'sgc-api-0001': 1100000000,
        'sgc-db-0002': 200000000,
        'other-web-0003': 800000000,
      },
      containerNames: <String, String>{
        'sgc-api-0001': 'sgc-api',
        'sgc-db-0002': 'sgc-postgres',
        'other-web-0003': 'other-nginx',
      },
    ),
  ];

  return DockerState(
    hostsLoaded: true,
    selectedHostKey: _hostKey,
    hosts: const <DockerHostView>[
      DockerHostView(
        key: _hostKey,
        name: 'Servidor Prod',
        kind: 'agent',
        online: true,
        agentId: 7,
        dockerAvailable: true,
        composeAvailable: true,
        policy: <String>['read', 'lifecycle'],
      ),
    ],
    hostStates: <String, DockerHostState>{
      _hostKey: DockerHostState(
        status: const DockerStatusResponse(
          available: true,
          cpus: 4,
          memoryTotalBytes: 8 * _gib,
        ),
        containers: <DockerContainerSummary>[
          apiContainer,
          dbContainer,
          otherContainer,
        ],
        metrics: metrics,
        aggregateHistory: history,
      ),
    },
  );
}

void main() {
  group('Pure project usage calculations', () {
    test('usageThresholdTone maps thresholds accurately', () {
      expect(usageThresholdTone(10), SemanticTone.primary);
      expect(usageThresholdTone(65), SemanticTone.warning);
      expect(usageThresholdTone(85), SemanticTone.error);
      expect(
        usageThresholdTone(
          50,
          normal: SemanticTone.info,
          warningAt: 75,
          errorAt: 90,
        ),
        SemanticTone.info,
      );
      expect(
        usageThresholdTone(
          80,
          normal: SemanticTone.info,
          warningAt: 75,
          errorAt: 90,
        ),
        SemanticTone.warning,
      );
      expect(
        usageThresholdTone(
          92,
          normal: SemanticTone.info,
          warningAt: 75,
          errorAt: 90,
        ),
        SemanticTone.error,
      );
    });

    test('containerProjectShare handles normal, zero and invalid values', () {
      expect(containerProjectShare(15, 20), closeTo(75.0, 0.001));
      expect(containerProjectShare(5, 20), closeTo(25.0, 0.001));
      expect(containerProjectShare(10, 0), 0);
      expect(containerProjectShare(-1, 20), 0);
      expect(containerProjectShare(double.nan, 20), 0);
      expect(containerProjectShare(30, 20), 100);
    });

    test(
      'resolveMemoryBarMetrics prefers container limit and falls back to host RAM',
      () {
        final withLimit = resolveMemoryBarMetrics(
          usageBytes: 512 * _mib,
          limitBytes: 2 * _gib,
          hostMemoryBytes: 8 * _gib,
        );
        expect(withLimit.hasDedicatedLimit, isTrue);
        expect(withLimit.referenceBytes, 2 * _gib);
        expect(withLimit.percentOfReference, closeTo(25.0, 0.001));
        expect(withLimit.progress, closeTo(0.25, 0.001));

        final withHostFallback = resolveMemoryBarMetrics(
          usageBytes: 1 * _gib,
          limitBytes: 0,
          hostMemoryBytes: 8 * _gib,
        );
        expect(withHostFallback.hasDedicatedLimit, isFalse);
        expect(withHostFallback.referenceBytes, 8 * _gib);
        expect(withHostFallback.percentOfReference, closeTo(12.5, 0.001));

        // cgroup v1 sentinel (limitBytes > hostMemoryBytes, ex.: ~8 EiB)
        final withCgroupV1Sentinel = resolveMemoryBarMetrics(
          usageBytes: 2 * _gib,
          limitBytes: 1 << 62,
          hostMemoryBytes: 8 * _gib,
        );
        expect(withCgroupV1Sentinel.hasDedicatedLimit, isFalse);
        expect(withCgroupV1Sentinel.referenceBytes, 8 * _gib);
        expect(withCgroupV1Sentinel.percentOfReference, closeTo(25.0, 0.001));
        expect(withCgroupV1Sentinel.progress, closeTo(0.25, 0.001));
      },
    );

    test('sparkline extractors return bounded series per container', () {
      final history = List<DockerAggregateSample>.generate(
        25,
        (i) => DockerAggregateSample(
          recordedAt: '2026-12-21T10:00:${i.toString().padLeft(2, '0')}Z',
          cpuPercent: i.toDouble(),
          memoryPercent: 10,
          memoryUsageBytes: i * _mib,
          networkReceivedBytes: 0,
          networkTransmittedBytes: 0,
          cpuByContainer: <String, double>{'c1': i.toDouble()},
          memoryByContainer: <String, int>{'c1': i * _mib},
          containerNames: const <String, String>{'c1': 'api'},
        ),
      );

      final cpu = containerCpuSparkline(history, 'c1', maxPoints: 10);
      expect(cpu.length, 10);
      expect(cpu.first, 15.0);
      expect(cpu.last, 24.0);

      final mem = containerMemorySparkline(history, 'c1', maxPoints: 5);
      expect(mem.length, 5);
      expect(mem.last, 24 * _mib.toDouble());
      expect(containerCpuSparkline(history, 'missing'), isEmpty);
    });

    test(
      'buildLiveProjectUsage filters only project containers, computes avg/peak/share and net deltas',
      () {
        final state = _buildSeededState();
        final host = state.current;
        final projectContainers = host.containers
            .where((c) => c.projectName == 'sgcv4')
            .toList(growable: false);

        final series = buildLiveProjectUsage(
          containers: projectContainers,
          history: host.aggregateHistory,
          metricFor: host.metricFor,
        );

        // Excludes 'other-nginx' completely
        expect(
          series.labels.values,
          containsAll(<String>['sgc-api', 'sgc-postgres']),
        );
        expect(series.labels.values, isNot(contains('other-nginx')));

        expect(series.totalCpuCurrent, closeTo(20.0, 0.001));
        expect(series.totalCpuAvg, closeTo(17.0, 0.001)); // (14 + 20) / 2
        expect(series.totalCpuPeak, closeTo(20.0, 0.001));

        // Ranked by CPU: sgc-api first (75%), sgc-postgres second (25%)
        expect(series.stats.first.name, 'sgc-api');
        expect(series.stats.first.cpuCurrent, closeTo(15.0, 0.001));
        expect(series.stats.first.cpuAvg, closeTo(12.5, 0.001));
        expect(series.stats.first.cpuPeak, closeTo(15.0, 0.001));
        expect(series.stats.first.cpuSharePercent, closeTo(75.0, 0.001));

        expect(series.stats.last.name, 'sgc-postgres');
        expect(series.stats.last.cpuSharePercent, closeTo(25.0, 0.001));

        // Network deltas on sample 2: sgc-api RX +1_000_000, sgc-postgres RX +500_000
        expect(series.networkRxSamples.length, 2);
        expect(series.networkRxSamples[0].values['sgc-api-0001'], 0);
        expect(series.networkRxSamples[1].values['sgc-api-0001'], 1000000);
        expect(series.networkRxSamples[1].values['sgc-db-0002'], 500000);
      },
    );

    test(
      'buildHistoricalProjectUsage aligns timestamps and aggregates avg/peak/network totals',
      () {
        final containers = <DockerContainerSummary>[
          _makeContainer(id: '1', name: 'sgc-api'),
          _makeContainer(id: '2', name: 'sgc-postgres'),
        ];

        final series = buildHistoricalProjectUsage(
          containers: containers,
          historyByName: const <String, List<ContainerHistoryPoint>>{
            'sgc-api': <ContainerHistoryPoint>[
              ContainerHistoryPoint(
                at: '2026-12-21T09:00:00Z',
                cpuAvg: 12.0,
                cpuMax: 24.0,
                memoryAvg: 600 * _mib,
                memoryMax: 700 * _mib,
                netRxBytes: 5000,
                netTxBytes: 3000,
                blockReadBytes: 0,
                blockWriteBytes: 0,
              ),
              ContainerHistoryPoint(
                at: '2026-12-21T09:05:00Z',
                cpuAvg: 18.0,
                cpuMax: 30.0,
                memoryAvg: 650 * _mib,
                memoryMax: 720 * _mib,
                netRxBytes: 7000,
                netTxBytes: 4000,
                blockReadBytes: 0,
                blockWriteBytes: 0,
              ),
            ],
            'sgc-postgres': <ContainerHistoryPoint>[
              ContainerHistoryPoint(
                at: '2026-12-21T09:05:00Z',
                cpuAvg: 6.0,
                cpuMax: 10.0,
                memoryAvg: 400 * _mib,
                memoryMax: 450 * _mib,
                netRxBytes: 2000,
                netTxBytes: 1000,
                blockReadBytes: 0,
                blockWriteBytes: 0,
              ),
            ],
          },
        );

        expect(series.cpuSamples.length, 2);
        expect(series.cpuSamples[0].values['sgc-api'], 12.0);
        expect(series.cpuSamples[0].values['sgc-postgres'], isNull);
        expect(series.cpuSamples[1].values['sgc-api'], 18.0);
        expect(series.cpuSamples[1].values['sgc-postgres'], 6.0);

        expect(series.totalCpuPeak, closeTo(40.0, 0.001)); // 30 + 10 at 09:05
        expect(series.totalNetRxBytes, 14000);
        expect(series.totalNetTxBytes, 8000);

        final apiStat = series.stats.firstWhere((s) => s.name == 'sgc-api');
        expect(apiStat.cpuAvg, closeTo(15.0, 0.001));
        expect(apiStat.cpuPeak, closeTo(30.0, 0.001));
        expect(apiStat.memoryPeakBytes, 720 * _mib);
        expect(apiStat.netRxBytes, 12000);
        expect(apiStat.netTxBytes, 7000);

        final byNet = sortProjectContainerStats(
          series.stats,
          ProjectUsageSortKey.network,
        );
        expect(byNet.first.name, 'sgc-api');
      },
    );
  });

  group('DockerContainersPage visual usage & ProjectUsageDialog', () {
    testWidgets(
      'renders visual CPU/RAM bars, sparklines, network badges and project share on desktop',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final api = _RecordingHistoryDockerApi(
          const <String, List<ContainerHistoryPoint>>{},
        );
        final notifier = _SeededProjectDockerNotifier(
          api: api,
          seed: _buildSeededState(),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthNotifier.new),
              dockerProvider.overrideWith(() => notifier),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(16),
                  child: DockerContainersPage(),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        // 3 containers × 2 bars (CPU + RAM) = 6 ResourceUsageBar widgets
        expect(find.byType(ResourceUsageBar), findsNWidgets(6));
        expect(find.byType(MiniSparkline), findsNWidgets(6));
        expect(find.byType(ContainerNetworkBadge), findsNWidgets(3));
        // Project share labels for sgcv4 (15/20 = 75%, 5/20 = 25%)
        expect(find.text('75% da CPU do projeto'), findsOneWidget);
        expect(find.text('25% da CPU do projeto'), findsOneWidget);
        expect(find.text('Uso do projeto'), findsNWidgets(2));
        expect(api.calls, isEmpty);
      },
    );

    testWidgets(
      'renders DockerContainersPage and fullscreen ProjectUsageDialog at 360x800 with zero overflow',
      (tester) async {
        tester.view.physicalSize = const Size(360, 800);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final api = _RecordingHistoryDockerApi(
          const <String, List<ContainerHistoryPoint>>{},
        );
        final notifier = _SeededProjectDockerNotifier(
          api: api,
          seed: _buildSeededState(),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthNotifier.new),
              dockerProvider.overrideWith(() => notifier),
            ],
            child: MaterialApp(
              theme: AppTheme.light(),
              home: const Scaffold(
                body: DockerLayoutScaffold(
                  activeTab: DockerTab.containers,
                  child: DockerContainersPage(),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        expect(find.byType(ResourceUsageBar), findsWidgets);
        expect(find.text('75% da CPU do projeto'), findsOneWidget);

        // Open ProjectUsageDialog for the second group ('sgcv4' is sorted after 'outro')
        final usageButtons = find.byTooltip('Uso do projeto');
        expect(usageButtons, findsNWidgets(2));
        await tester.ensureVisible(usageButtons.last);
        await tester.tap(usageButtons.last);
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        expect(find.byType(Dialog), findsOneWidget);
        expect(find.byType(ProjectUsageDialog), findsOneWidget);
        expect(find.text('Uso do projeto · sgcv4'), findsOneWidget);
        expect(find.byType(StackedContainerUsageChart), findsNWidgets(4));
        expect(find.text('Ranking por container'), findsOneWidget);
        expect(find.text('sgc-api'), findsWidgets);
        expect(find.text('sgc-postgres'), findsWidgets);
        // Zero HTTP calls in live SSE mode
        expect(api.calls, isEmpty);
      },
    );

    testWidgets(
      'ProjectUsageDialog uses SSE live updates with zero HTTP and fetches history once on window switch (zero polling)',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final api = _RecordingHistoryDockerApi(
          const <String, List<ContainerHistoryPoint>>{
            'sgc-api': <ContainerHistoryPoint>[
              ContainerHistoryPoint(
                at: '2026-12-21T08:00:00Z',
                cpuAvg: 11.0,
                cpuMax: 22.0,
                memoryAvg: 700 * _mib,
                memoryMax: 760 * _mib,
                netRxBytes: 500000,
                netTxBytes: 250000,
                blockReadBytes: 0,
                blockWriteBytes: 0,
              ),
              ContainerHistoryPoint(
                at: '2026-12-21T09:00:00Z',
                cpuAvg: 14.0,
                cpuMax: 28.0,
                memoryAvg: 720 * _mib,
                memoryMax: 780 * _mib,
                netRxBytes: 600000,
                netTxBytes: 300000,
                blockReadBytes: 0,
                blockWriteBytes: 0,
              ),
            ],
            'sgc-postgres': <ContainerHistoryPoint>[
              ContainerHistoryPoint(
                at: '2026-12-21T08:00:00Z',
                cpuAvg: 4.0,
                cpuMax: 8.0,
                memoryAvg: 500 * _mib,
                memoryMax: 520 * _mib,
                netRxBytes: 100000,
                netTxBytes: 50000,
                blockReadBytes: 0,
                blockWriteBytes: 0,
              ),
              ContainerHistoryPoint(
                at: '2026-12-21T09:00:00Z',
                cpuAvg: 5.0,
                cpuMax: 9.0,
                memoryAvg: 510 * _mib,
                memoryMax: 540 * _mib,
                netRxBytes: 150000,
                netTxBytes: 75000,
                blockReadBytes: 0,
                blockWriteBytes: 0,
              ),
            ],
          },
        );
        final notifier = _SeededProjectDockerNotifier(
          api: api,
          seed: _buildSeededState(),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthNotifier.new),
              dockerProvider.overrideWith(() => notifier),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(16),
                  child: DockerContainersPage(),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Open dialog for sgcv4 (2nd project alphabetically: outro, sgcv4)
        await tester.tap(find.text('Uso do projeto').last);
        await tester.pumpAndSettle();

        expect(find.text('Uso do projeto · sgcv4'), findsOneWidget);
        expect(api.calls, isEmpty, reason: 'modo Ao vivo usa somente SSE');

        // Push a new SSE snapshot while dialog is open -> updates live, zero HTTP
        notifier.applyLiveSnapshot(<String, dynamic>{
          'hostKey': _hostKey,
          'status': <String, dynamic>{
            'available': true,
            'cpus': 4,
            'memoryTotalBytes': 8 * _gib,
          },
          'metrics': <String, dynamic>{
            'dockerAvailable': true,
            'collectedAt': '2026-12-21T10:00:20Z',
            'containers': <Map<String, dynamic>>[
              <String, dynamic>{
                'containerId': 'sgc-api-0001',
                'containerName': 'sgc-api',
                'projectName': 'sgcv4',
                'imageName': 'sgc:latest',
                'status': 'running',
                'cpu': <String, dynamic>{'usagePercent': 35.0},
                'memory': <String, dynamic>{
                  'usageBytes': 800 * _mib,
                  'limitBytes': 2 * _gib,
                  'usagePercent': 39.0,
                },
                'network': <String, dynamic>{
                  'receivedBytes': 1265000000,
                  'transmittedBytes': 1104000000,
                },
                'blockIo': <String, dynamic>{'readBytes': 0, 'writeBytes': 0},
              },
              <String, dynamic>{
                'containerId': 'sgc-db-0002',
                'containerName': 'sgc-postgres',
                'projectName': 'sgcv4',
                'imageName': 'sgc:latest',
                'status': 'running',
                'cpu': <String, dynamic>{'usagePercent': 5.0},
                'memory': <String, dynamic>{
                  'usageBytes': 512 * _mib,
                  'limitBytes': 4 * _gib,
                  'usagePercent': 12.5,
                },
                'network': <String, dynamic>{
                  'receivedBytes': 301000000,
                  'transmittedBytes': 200500000,
                },
                'blockIo': <String, dynamic>{'readBytes': 0, 'writeBytes': 0},
              },
            ],
          },
        });
        await tester.pumpAndSettle();

        expect(api.calls, isEmpty, reason: 'SSE atualiza sem chamadas HTTP');
        expect(find.text('40,0%'), findsWidgets);

        // Switch to 24h persisted history -> exactly 1 call per project container
        await tester.tap(find.text('24h'));
        await tester.pumpAndSettle();

        expect(
          api.calls,
          unorderedEquals(<String>[
            'history:sgc-api:24h',
            'history:sgc-postgres:24h',
          ]),
        );
        expect(find.byType(StackedContainerUsageChart), findsNWidgets(4));

        // Wait 30s simulated time -> verify zero periodic polling
        await tester.pump(const Duration(seconds: 30));
        expect(
          api.calls.length,
          2,
          reason: 'nenhuma chamada HTTP periódica (AGENTS.md §9)',
        );

        // Switch back to Ao vivo -> zero extra HTTP calls
        await tester.tap(find.text('Ao vivo'));
        await tester.pumpAndSettle();
        expect(api.calls.length, 2);
      },
    );

    testWidgets(
      'rapid window switch discards stale 1h response when 24h completes first',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final api = _ControllableHistoryDockerApi();
        final notifier = _SeededProjectDockerNotifier(
          api: api,
          seed: _buildSeededState(),
        );

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthNotifier.new),
              dockerProvider.overrideWith(() => notifier),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(16),
                  child: DockerContainersPage(),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        await tester.tap(find.text('Uso do projeto').last);
        await tester.pumpAndSettle();

        // Start 1h request (kept pending), then quickly switch to 24h
        await tester.tap(find.text('1h'));
        await tester.pump();
        await tester.tap(find.text('24h'));
        await tester.pump();

        // Complete 24h FIRST with distinct values (cpuAvg 33.0 / 7.0 -> sum 40.0%)
        api.pending['sgc-api:24h']!.complete(
          const ContainerHistoryResponse(
            hostKey: _hostKey,
            containerName: 'sgc-api',
            range: '24h',
            stepMinutes: 5,
            points: <ContainerHistoryPoint>[
              ContainerHistoryPoint(
                at: '2026-12-21T08:00:00Z',
                cpuAvg: 33.0,
                cpuMax: 45.0,
                memoryAvg: 700 * _mib,
                memoryMax: 750 * _mib,
                netRxBytes: 1500000,
                netTxBytes: 500000,
                blockReadBytes: 0,
                blockWriteBytes: 0,
              ),
            ],
          ),
        );
        api.pending['sgc-postgres:24h']!.complete(
          const ContainerHistoryResponse(
            hostKey: _hostKey,
            containerName: 'sgc-postgres',
            range: '24h',
            stepMinutes: 5,
            points: <ContainerHistoryPoint>[
              ContainerHistoryPoint(
                at: '2026-12-21T08:00:00Z',
                cpuAvg: 7.0,
                cpuMax: 10.0,
                memoryAvg: 300 * _mib,
                memoryMax: 350 * _mib,
                netRxBytes: 500000,
                netTxBytes: 200000,
                blockReadBytes: 0,
                blockWriteBytes: 0,
              ),
            ],
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('40,0%'), findsWidgets);
        expect(find.textContaining('Média: 40,0%'), findsOneWidget);

        // Now resolve stale 1h requests with completely different values (91%)
        api.pending['sgc-api:1h']!.complete(
          const ContainerHistoryResponse(
            hostKey: _hostKey,
            containerName: 'sgc-api',
            range: '1h',
            stepMinutes: 1,
            points: <ContainerHistoryPoint>[
              ContainerHistoryPoint(
                at: '2026-12-21T09:50:00Z',
                cpuAvg: 91.0,
                cpuMax: 99.0,
                memoryAvg: 900 * _mib,
                memoryMax: 950 * _mib,
                netRxBytes: 1000,
                netTxBytes: 1000,
                blockReadBytes: 0,
                blockWriteBytes: 0,
              ),
            ],
          ),
        );
        api.pending['sgc-postgres:1h']!.complete(
          const ContainerHistoryResponse(
            hostKey: _hostKey,
            containerName: 'sgc-postgres',
            range: '1h',
            stepMinutes: 1,
            points: <ContainerHistoryPoint>[],
          ),
        );
        await tester.pumpAndSettle();

        // Stale 1h response must NOT overwrite 24h view
        expect(find.text('40,0%'), findsWidgets);
        expect(find.text('91,0%'), findsNothing);
      },
    );

    testWidgets(
      'handles empty SSE buffer, stopped containers (metric == null) and zero totals without errors',
      (tester) async {
        tester.view.physicalSize = const Size(360, 800);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final idle = _makeContainer(
          id: 'idle-1',
          name: 'worker-idle',
          project: 'zero-app',
          state: 'running',
        );
        final stopped = _makeContainer(
          id: 'stop-2',
          name: 'worker-stopped',
          project: 'zero-app',
          state: 'exited',
        );

        final seed = DockerState(
          hostsLoaded: true,
          selectedHostKey: _hostKey,
          hosts: const <DockerHostView>[
            DockerHostView(
              key: _hostKey,
              name: 'Host Zero',
              kind: 'agent',
              online: true,
              agentId: 7,
              dockerAvailable: true,
              composeAvailable: true,
              policy: <String>['read', 'lifecycle'],
            ),
          ],
          hostStates: <String, DockerHostState>{
            _hostKey: DockerHostState(
              status: const DockerStatusResponse(
                available: true,
                cpus: 2,
                memoryTotalBytes: 0,
              ),
              containers: <DockerContainerSummary>[idle, stopped],
              metrics: DockerMetricsResponse(
                dockerAvailable: true,
                collectedAt: '2026-12-21T10:00:00Z',
                containers: <DockerContainerMetrics>[
                  _makeMetric(
                    id: 'idle-1',
                    name: 'worker-idle',
                    project: 'zero-app',
                    cpu: 0,
                    memBytes: 0,
                    memLimitBytes: 0,
                    rxBytes: 0,
                    txBytes: 0,
                  ),
                ],
              ),
              aggregateHistory: const <DockerAggregateSample>[],
            ),
          },
        );

        final api = _RecordingHistoryDockerApi(
          const <String, List<ContainerHistoryPoint>>{},
        );
        final notifier = _SeededProjectDockerNotifier(api: api, seed: seed);

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthNotifier.new),
              dockerProvider.overrideWith(() => notifier),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(12),
                  child: DockerContainersPage(),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        expect(find.text('worker-idle'), findsOneWidget);
        expect(find.text('worker-stopped'), findsOneWidget);
        expect(find.text('Exited (0)'), findsOneWidget);

        await tester.tap(find.byTooltip('Uso do projeto'));
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        expect(find.text('Uso do projeto · zero-app'), findsOneWidget);
        expect(
          find.text('Aguardando métricas ao vivo do projeto...'),
          findsNWidgets(4),
        );
        expect(api.calls, isEmpty);
      },
    );

    testWidgets(
      'project with 9 containers maps ranked rows 7..9 to kOthersLayerColor without colliding with top 6',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 1100);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final containers = List<DockerContainerSummary>.generate(
          9,
          (i) => _makeContainer(
            id: 'sgc-c${i + 1}',
            name: 'sgc-svc-${i + 1}',
            project: 'sgcv4',
          ),
        );
        final metricsList = List<DockerContainerMetrics>.generate(
          9,
          (i) => _makeMetric(
            id: 'sgc-c${i + 1}',
            name: 'sgc-svc-${i + 1}',
            project: 'sgcv4',
            // Descending CPU so svc-1..svc-6 are top 6 and svc-7..svc-9 fall in Outros (3)
            cpu: (9 - i) * 3.0,
            memBytes: (9 - i) * 100 * _mib,
            memLimitBytes: 4 * _gib,
            rxBytes: (9 - i) * 100000,
            txBytes: (9 - i) * 50000,
          ),
        );
        final cpuMap = <String, double>{
          for (var i = 0; i < 9; i++) 'sgc-c${i + 1}': (9 - i) * 3.0,
        };
        final memMap = <String, int>{
          for (var i = 0; i < 9; i++) 'sgc-c${i + 1}': (9 - i) * 100 * _mib,
        };
        final namesMap = <String, String>{
          for (var i = 0; i < 9; i++) 'sgc-c${i + 1}': 'sgc-svc-${i + 1}',
        };

        final seed = DockerState(
          hostsLoaded: true,
          selectedHostKey: _hostKey,
          hosts: const <DockerHostView>[
            DockerHostView(
              key: _hostKey,
              name: 'Host 9',
              kind: 'agent',
              online: true,
              agentId: 7,
              dockerAvailable: true,
              composeAvailable: true,
              policy: <String>['read'],
            ),
          ],
          hostStates: <String, DockerHostState>{
            _hostKey: DockerHostState(
              status: const DockerStatusResponse(
                available: true,
                cpus: 4,
                memoryTotalBytes: 8 * _gib,
              ),
              containers: containers,
              metrics: DockerMetricsResponse(
                dockerAvailable: true,
                collectedAt: '2026-12-21T10:00:05Z',
                containers: metricsList,
              ),
              aggregateHistory: <DockerAggregateSample>[
                DockerAggregateSample(
                  recordedAt: '2026-12-21T10:00:05Z',
                  cpuPercent: 135.0,
                  memoryPercent: 55.0,
                  memoryUsageBytes: 4500 * _mib,
                  networkReceivedBytes: 4500000,
                  networkTransmittedBytes: 2250000,
                  cpuByContainer: cpuMap,
                  memoryByContainer: memMap,
                  containerNames: namesMap,
                ),
              ],
            ),
          },
        );

        final api = _RecordingHistoryDockerApi(
          const <String, List<ContainerHistoryPoint>>{},
        );
        final notifier = _SeededProjectDockerNotifier(api: api, seed: seed);

        await tester.pumpWidget(
          ProviderScope(
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuthNotifier.new),
              dockerProvider.overrideWith(() => notifier),
            ],
            child: MaterialApp(
              theme: AppTheme.dark(),
              home: const Scaffold(
                body: SingleChildScrollView(
                  padding: EdgeInsets.all(16),
                  child: DockerContainersPage(),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        await tester.tap(find.text('Uso do projeto'));
        await tester.pumpAndSettle();

        Color dotColorOf(String id) {
          final container = tester.widget<Container>(
            find.byKey(ValueKey<String>('project-usage-dot-$id')),
          );
          return (container.decoration! as BoxDecoration).color!;
        }

        // Top 6 receive distinct palette colors; 7..9 match kOthersLayerColor
        final top6Colors = <Color>{
          for (var i = 1; i <= 6; i++) dotColorOf('sgc-c$i'),
        };
        expect(top6Colors.length, 6);
        expect(top6Colors, isNot(contains(kOthersLayerColor)));

        for (var i = 7; i <= 9; i++) {
          expect(dotColorOf('sgc-c$i'), kOthersLayerColor);
        }
      },
    );
  });
}
