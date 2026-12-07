import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/plugin_presentation.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/pages/plugins_page.dart';
import 'package:netmonitor_app/features/plugins/providers/plugins_provider.dart';
import 'package:netmonitor_app/features/plugins/widgets/device_plugins_tab.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_devices_sheet.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

class _AdminAuth extends AuthNotifier {
  @override
  AuthState build() => const AuthState(
    token: 't',
    initialized: true,
    user: AuthUser(
      id: 1,
      email: 'admin@netmonitor.local',
      fullName: 'Admin',
      role: UserRole.admin,
    ),
  );
}

const PluginSummary _generalActiveWifi = PluginSummary(
  id: 1,
  slug: 'openwrt-wifi',
  name: 'Rede Wi-Fi (OpenWrt)',
  version: '2.8.0',
  description: 'Gerencia redes Wi-Fi em vários roteadores OpenWrt.',
  source: 'builtin',
  status: 'active',
  installedCount: 2,
  transports: <String>['ssh'],
  surfaces: <String>['device', 'fleet'],
  fleet: PluginFleetSpec(title: 'Rede Wi-Fi'),
  actions: <PluginAction>[PluginAction(name: 'status', title: 'Ler estado')],
);

const PluginSummary _deviceAvailableBuiltin = PluginSummary(
  id: 2,
  slug: 'openwrt-packages',
  name: 'Gerenciador de pacotes',
  version: '1.0.0',
  description: 'Instala e remove pacotes em um roteador OpenWrt.',
  source: 'builtin',
  status: 'disabled',
  autoEnable: true,
  installedCount: 0,
  transports: <String>['ssh'],
  surfaces: <String>['device'],
);

const PluginSummary _deviceManuallyDisabled = PluginSummary(
  id: 3,
  slug: 'mikrotik-routeros',
  name: 'MikroTik RouterOS',
  version: '1.0.0',
  description: 'Estado do sistema e interfaces no RouterOS.',
  source: 'builtin',
  status: 'disabled',
  autoEnable: false,
  installedCount: 1,
  transports: <String>['ssh'],
  surfaces: <String>['device'],
);

const PluginSummary _deviceExclusive = PluginSummary(
  id: 4,
  slug: 'script-rb-lab',
  name: 'Diagnóstico RB Lab',
  version: '1.0.0',
  description: 'Script exclusivo do roteador do laboratório.',
  scope: 'device',
  deviceId: 9,
  deviceName: 'RB-Lab',
  source: 'user',
  status: 'active',
  installedCount: 1,
  transports: <String>['ssh'],
  surfaces: <String>['device'],
);

class _FakePluginsNotifier extends PluginsNotifier {
  _FakePluginsNotifier({
    this.initialLibrary = const <PluginSummary>[],
    this.initialDeviceViews = const <int, DevicePluginsView>{},
    this.devicesViewByPlugin = const <int, PluginDevicesView>{},
  });

  final List<PluginSummary> initialLibrary;
  final Map<int, DevicePluginsView> initialDeviceViews;
  final Map<int, PluginDevicesView> devicesViewByPlugin;

  final List<(int deviceId, int pluginId)> installedCalls = <(int, int)>[];
  final List<(int deviceId, int pluginId)> uninstalledCalls = <(int, int)>[];
  final List<(int pluginId, String step)> lifecycleCalls = <(int, String)>[];

  @override
  PluginsState build() =>
      PluginsState(library: initialLibrary, deviceViews: initialDeviceViews);

  @override
  Future<void> fetchLibrary() async {}

  @override
  Future<void> loadDevice(int deviceId) async {}

  @override
  Future<PluginDevicesView> fetchPluginDevices(int id) async {
    return devicesViewByPlugin[id] ??
        PluginDevicesView(plugin: initialLibrary.firstWhere((p) => p.id == id));
  }

  @override
  Future<void> installPlugin(int deviceId, int pluginId) async {
    installedCalls.add((deviceId, pluginId));
  }

  @override
  Future<void> uninstallPlugin(int deviceId, int pluginId) async {
    uninstalledCalls.add((deviceId, pluginId));
  }

  @override
  Future<PluginDetail> lifecycle(
    int id,
    String step, {
    int? refreshDeviceId,
  }) async {
    lifecycleCalls.add((id, step));
    final current = state.library.firstWhere((p) => p.id == id);
    return PluginDetail(
      summary: current,
      package: const PluginPackage(manifest: <String, dynamic>{}, script: ''),
    );
  }
}

Widget _wrap(Widget child, {required List<Override> overrides}) {
  return ProviderScope(
    overrides: overrides,
    child: MaterialApp(
      theme: AppTheme.light(),
      home: Scaffold(body: child),
    ),
  );
}

void main() {
  group('Plugin kind & effective status presentation (SOLID/DRY)', () {
    test('classifies general vs device-only vs exclusive vs available', () {
      expect(_generalActiveWifi.isGeneral, isTrue);
      expect(_generalActiveWifi.isDeviceOnly, isFalse);

      expect(_deviceAvailableBuiltin.isGeneral, isFalse);
      expect(_deviceAvailableBuiltin.isDeviceOnly, isTrue);
      expect(_deviceAvailableBuiltin.isNeverActivatedBuiltin, isTrue);

      expect(_deviceManuallyDisabled.isNeverActivatedBuiltin, isFalse);
      expect(_deviceExclusive.isExclusiveToDevice, isTrue);

      final avail = pluginEffectiveStatusPresentation(
        _deviceAvailableBuiltin.status,
        isNeverActivatedBuiltin:
            _deviceAvailableBuiltin.isNeverActivatedBuiltin,
      );
      expect(avail.label, 'Disponível');
      expect(avail.tone, SemanticTone.info);

      final disabled = pluginEffectiveStatusPresentation(
        _deviceManuallyDisabled.status,
        isNeverActivatedBuiltin:
            _deviceManuallyDisabled.isNeverActivatedBuiltin,
      );
      expect(disabled.label, 'Desativado');

      expect(
        pluginKindPresentation(PluginKind.general).label,
        'Geral · Multi-dispositivo',
      );
      expect(
        pluginKindPresentation(PluginKind.general).tone,
        SemanticTone.plugin,
      );
      expect(
        pluginKindPresentation(PluginKind.device).label,
        'Por dispositivo',
      );
      expect(pluginKindPresentation(PluginKind.device).tone, SemanticTone.info);
      expect(
        pluginExclusiveBadgeLabel(deviceName: 'RB-Lab', deviceId: 9),
        'Exclusivo · RB-Lab',
      );
    });
  });

  group('PluginsPage organization & unified installation UX', () {
    testWidgets(
      'separates General and Per-device sections, removes confusing Reativar/Ver código buttons, and opens unified install sheet',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 960);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final fakeNotifier = _FakePluginsNotifier(
          initialLibrary: const <PluginSummary>[
            _generalActiveWifi,
            _deviceAvailableBuiltin,
            _deviceManuallyDisabled,
            _deviceExclusive,
          ],
          devicesViewByPlugin: <int, PluginDevicesView>{
            2: const PluginDevicesView(
              plugin: _deviceAvailableBuiltin,
              installed: <PluginDeviceTarget>[],
              available: <PluginDeviceTarget>[
                PluginDeviceTarget(
                  deviceId: 2,
                  deviceName: 'Roteador Sala',
                  ipAddress: '192.168.1.1',
                  platform: 'openwrt',
                  compatibility: 'likely',
                ),
                PluginDeviceTarget(
                  deviceId: 3,
                  deviceName: 'Core MikroTik',
                  ipAddress: '192.168.1.2',
                  platform: 'routeros',
                  compatibility: 'incompatible',
                  reasons: <String>['plataforma routeros não suportada'],
                ),
              ],
            ),
          },
        );

        await tester.pumpWidget(
          _wrap(
            const Padding(padding: EdgeInsets.all(16), child: PluginsPage()),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuth.new),
              pluginsProvider.overrideWith(() => fakeNotifier),
            ],
          ),
        );
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        // Clear section headers explaining both plugin types
        expect(find.text('Plugins gerais (Multi-dispositivo)'), findsOneWidget);
        expect(
          find.text('Plugins por dispositivo (Individual)'),
          findsOneWidget,
        );
        // No confusing "Reativar" button anywhere
        expect(find.text('Reativar'), findsNothing);
        // Never-activated builtin shows "Disponível" + "Instalar" (no prominent "Ver código")
        expect(find.text('Disponível'), findsOneWidget);
        expect(find.text('Ver código'), findsNothing);
        // Clear type & scope badges
        expect(find.text('Geral · Multi-dispositivo'), findsOneWidget);
        expect(find.text('Exclusivo · RB-Lab'), findsOneWidget);
        expect(find.text('Abrir aplicativo'), findsOneWidget);
        expect(find.text('Dispositivos (2)'), findsOneWidget);
        expect(find.text('Abrir no dispositivo'), findsOneWidget);

        // Tap "Instalar" on Gerenciador de pacotes → opens PluginDevicesSheet
        final installBtn = find.widgetWithText(FilledButton, 'Instalar').first;
        await tester.scrollUntilVisible(
          installBtn,
          200,
          scrollable: find.byType(Scrollable).first,
        );
        await tester.pumpAndSettle();
        await tester.tap(installBtn);
        await tester.pumpAndSettle();

        expect(find.byType(PluginDevicesSheet), findsOneWidget);
        expect(find.text('Roteador Sala'), findsOneWidget);
        expect(find.text('Incompatíveis (1)'), findsOneWidget);

        // Tap "Ativar e instalar" inside the unified sheet
        await tester.tap(find.text('Ativar e instalar'));
        await tester.pumpAndSettle();
        expect(fakeNotifier.installedCalls, const <(int, int)>[(2, 2)]);
      },
    );

    testWidgets(
      'filters by General vs Per-device cleanly at 390x844 mobile viewport',
      (tester) async {
        tester.view.physicalSize = const Size(390, 844);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final fakeNotifier = _FakePluginsNotifier(
          initialLibrary: const <PluginSummary>[
            _generalActiveWifi,
            _deviceAvailableBuiltin,
          ],
        );

        await tester.pumpWidget(
          _wrap(
            const Padding(padding: EdgeInsets.all(12), child: PluginsPage()),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuth.new),
              pluginsProvider.overrideWith(() => fakeNotifier),
            ],
          ),
        );
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        // Filter to Gerais only
        await tester.tap(find.widgetWithText(ChoiceChip, 'Gerais'));
        await tester.pumpAndSettle();
        expect(find.text('Rede Wi-Fi (OpenWrt)'), findsOneWidget);
        expect(find.text('Gerenciador de pacotes'), findsNothing);
      },
    );
  });

  group('DevicePluginsTab catalog separation & clarity', () {
    testWidgets(
      'separates General and Per-device plugins in catalog and labels disabled builtins as Ativar e instalar',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 960);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(() {
          tester.view.resetPhysicalSize();
          tester.view.resetDevicePixelRatio();
        });

        final fakeNotifier = _FakePluginsNotifier(
          initialDeviceViews: const <int, DevicePluginsView>{
            2: DevicePluginsView(
              deviceId: 2,
              platform: 'openwrt',
              firmware: '24.10.0',
              plugins: <DevicePluginItem>[
                DevicePluginItem(
                  plugin: _generalActiveWifi,
                  compatibility: 'likely',
                  installed: false,
                ),
                DevicePluginItem(
                  plugin: _deviceAvailableBuiltin,
                  compatibility: 'likely',
                  installed: false,
                ),
              ],
            ),
          },
        );

        await tester.pumpWidget(
          _wrap(
            const Padding(
              padding: EdgeInsets.all(16),
              child: DevicePluginsTab(deviceId: 2),
            ),
            overrides: <Override>[
              authProvider.overrideWith(_AdminAuth.new),
              pluginsProvider.overrideWith(() => fakeNotifier),
            ],
          ),
        );
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        expect(find.text('Plugins gerais (Multi-dispositivo)'), findsOneWidget);
        expect(
          find.text('Plugins por dispositivo (Individual)'),
          findsOneWidget,
        );
        expect(
          find.text('Também vincula este dispositivo ao aplicativo geral.'),
          findsOneWidget,
        );
        expect(find.text('Ativar e instalar'), findsOneWidget);
        expect(find.text('Central de plugins'), findsOneWidget);
      },
    );
  });
}
