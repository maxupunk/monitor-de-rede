import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show Override;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/auth/area_access.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/providers/plugins_provider.dart';
import 'package:netmonitor_app/features/plugins/widgets/device_plugin_installed_section.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_approval_dialog.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Só o administrador opera plugin (o servidor responde 403 aos outros): a
/// tela não oferece, nem dispara sozinha, o que seria recusado.

class _Auth extends AuthNotifier {
  _Auth(this.role);

  final UserRole role;

  @override
  AuthState build() => AuthState(
    token: 't',
    initialized: true,
    user: AuthUser(id: 1, email: 'a@b.local', fullName: 'A', role: role),
  );
}

class _Plugins extends PluginsNotifier {
  _Plugins(this.initial);

  final PluginsState initial;
  final List<String> calls = <String>[];

  @override
  PluginsState build() => initial;

  @override
  Future<int> runAction({
    required int deviceId,
    required int pluginId,
    required String action,
    Map<String, dynamic> params = const <String, dynamic>{},
    bool confirmWrite = false,
  }) async {
    calls.add(action);
    return 1;
  }

  @override
  Future<void> respondApproval(String key, {required bool approved}) async {
    calls.add('$key=$approved');
  }
}

PluginSummary _plugin() => PluginSummary.fromJson(<String, dynamic>{
  'id': 3,
  'slug': 'dhcp',
  'name': 'DHCP',
  'version': '1.0.0',
  'status': 'active',
  'actions': <Map<String, dynamic>>[
    <String, dynamic>{'id': 'listar', 'title': 'Listar IPs', 'effect': 'read'},
  ],
  'list': <String, dynamic>{
    'title': 'IPs',
    'source': 'listar',
    'sourceAction': 'listar',
    'itemsKey': 'items',
    'columns': <Map<String, dynamic>>[
      <String, dynamic>{'key': 'ip', 'label': 'IP'},
    ],
  },
});

Future<_Plugins> _pump(
  WidgetTester tester, {
  required UserRole role,
  required Widget child,
  PluginsState state = const PluginsState(),
  Size size = const Size(1280, 900),
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final plugins = _Plugins(state);
  await tester.pumpWidget(
    ProviderScope(
      overrides: <Override>[
        authProvider.overrideWith(() => _Auth(role)),
        pluginsProvider.overrideWith(() => plugins),
      ],
      child: MaterialApp(
        theme: AppTheme.light(),
        home: Scaffold(body: child),
      ),
    ),
  );
  await tester.pumpAndSettle();
  return plugins;
}

Widget _section({required bool isAdmin}) => SingleChildScrollView(
  child: DevicePluginInstalledSection(
    deviceId: 2,
    item: DevicePluginItem(
      plugin: _plugin(),
      installed: true,
      compatibility: 'likely',
    ),
    isAdmin: isAdmin,
    activeRun: null,
    draft: const <String, dynamic>{},
    onDraftChanged: (_) {},
    onRunAction: (_, _, {initialValues, titleOverride}) async {},
    onActiveRunChanged: (_) {},
    onUninstalled: () {},
    runPluginOp: (op, {successMessage}) => op(),
  ),
);

PluginsState _waiting(String command) => PluginsState(
  pendingApprovals: <PluginApprovalRequest>[
    PluginApprovalRequest(
      key: '1:1',
      runId: 1,
      deviceId: 2,
      deviceName: 'AP Sala',
      pluginName: 'Rascunho',
      action: 'alterar',
      transport: 'ssh',
      effect: 'write',
      summary: command,
      expiresAt: '',
    ),
  ],
);

void main() {
  testWidgets('quem não administra não dispara leitura que daria 403', (
    tester,
  ) async {
    final plugins = await _pump(
      tester,
      role: UserRole.operator,
      child: _section(isAdmin: false),
    );
    expect(plugins.calls, isEmpty);
    final button = tester.widget<ButtonStyleButton>(
      find.ancestor(
        of: find.text('Listar IPs'),
        matching: find.bySubtype<ButtonStyleButton>(),
      ),
    );
    expect(button.onPressed, isNull);
    expect(find.textContaining('administrador'), findsWidgets);
  });

  testWidgets('o administrador continua lendo a lista ao abrir', (
    tester,
  ) async {
    final plugins = await _pump(
      tester,
      role: UserRole.admin,
      child: _section(isAdmin: true),
    );
    expect(plugins.calls, <String>['listar']);
  });

  testWidgets('pedido de aprovação só cobre a tela de quem pode responder', (
    tester,
  ) async {
    await _pump(
      tester,
      role: UserRole.viewer,
      state: _waiting('uci commit'),
      child: const Stack(children: <Widget>[PluginApprovalOverlay()]),
    );
    expect(find.text('Aprovar'), findsNothing);
  });

  testWidgets('comando longo não tira os botões da tela do celular', (
    tester,
  ) async {
    final plugins = await _pump(
      tester,
      role: UserRole.admin,
      size: const Size(360, 640),
      state: _waiting(
        List<String>.generate(80, (i) => 'uci set wireless.r$i=1').join('\n'),
      ),
      child: const Stack(children: <Widget>[PluginApprovalOverlay()]),
    );
    expect(tester.takeException(), isNull);
    await tester.tap(find.text('Aprovar'));
    await tester.pump();
    expect(plugins.calls, <String>['1:1=true']);
  });
}
