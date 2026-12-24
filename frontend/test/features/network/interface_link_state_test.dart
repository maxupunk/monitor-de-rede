import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/network/models/device_models.dart';
import 'package:netmonitor_app/features/network/widgets/interface_link_state.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

InterfaceLinkState _state(Map<String, dynamic> json) =>
    DeviceInterfaceModel.fromJson(<String, dynamic>{
      'id': 1,
      ...json,
    }).linkState;

void main() {
  test('desligada no equipamento é diferente de sem link', () {
    expect(
      _state(const <String, dynamic>{
        'deviceAdminStatus': 'down',
        'operStatus': 'down',
      }),
      InterfaceLinkState.disabled,
    );
    expect(
      _state(const <String, dynamic>{
        'deviceAdminStatus': 'up',
        'operStatus': 'lowerLayerDown',
      }),
      InterfaceLinkState.noLink,
    );
    expect(
      _state(const <String, dynamic>{
        'deviceAdminStatus': 'up',
        'operStatus': 'up',
      }),
      InterfaceLinkState.up,
    );
  });

  test('a escolha de não acompanhar a porta não a mostra desligada', () {
    expect(
      _state(const <String, dynamic>{
        'adminStatus': 'down',
        'deviceAdminStatus': null,
        'operStatus': 'down',
      }),
      InterfaceLinkState.noLink,
    );
    // Criada à mão: nada foi lido do equipamento.
    expect(_state(const <String, dynamic>{}), InterfaceLinkState.unknown);
  });

  test('a varredura ao vivo traz o estado do equipamento', () {
    expect(
      _state(const <String, dynamic>{
        'ifAdminStatus': 'down',
        'ifOperStatus': 'down',
      }),
      InterfaceLinkState.disabled,
    );
  });

  testWidgets('os textos separam os dois casos', (tester) async {
    await tester.pumpWidget(
      MaterialApp(
        theme: AppTheme.light(),
        home: const Scaffold(
          body: Column(
            children: <Widget>[
              InterfaceLinkIndicator(state: InterfaceLinkState.disabled),
              InterfaceLinkIndicator(state: InterfaceLinkState.noLink),
            ],
          ),
        ),
      ),
    );
    expect(find.text('Desligada'), findsOneWidget);
    expect(find.text('Sem link'), findsOneWidget);
    expect(find.byType(Tooltip), findsOneWidget);
  });
}
