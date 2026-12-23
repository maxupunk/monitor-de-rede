import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/plugins/utils/plugin_settings_logic.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_settings_form.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// O formulário do esquema não pode mostrar um valor e enviar outro, nem
/// estragar o que ele não sabe editar.
class _Host extends StatefulWidget {
  const _Host({required this.schema, required this.values, this.reveal});

  final Map<String, dynamic> schema;
  final Map<String, dynamic> values;
  final Future<String?> Function(String, String)? reveal;

  @override
  State<_Host> createState() => _HostState();
}

class _HostState extends State<_Host> {
  late Map<String, dynamic> values = widget.values;

  void replace(Map<String, dynamic> next) => setState(() => values = next);

  @override
  Widget build(BuildContext context) => PluginSettingsForm(
    schema: widget.schema,
    values: values,
    onChanged: replace,
    onRevealSecret: widget.reveal,
  );
}

Future<_HostState> _pump(WidgetTester tester, _Host host) async {
  await tester.pumpWidget(
    MaterialApp(
      theme: AppTheme.light(),
      home: Scaffold(body: SingleChildScrollView(child: host)),
    ),
  );
  return tester.state<_HostState>(find.byType(_Host));
}

void main() {
  testWidgets('senha revelada aparece mesmo com o campo já à mostra', (
    tester,
  ) async {
    final state = await _pump(
      tester,
      _Host(
        schema: const <String, dynamic>{
          'properties': <String, dynamic>{
            'password': <String, dynamic>{
              'type': 'string',
              'title': 'Senha',
              'secret': true,
              'reveal': 'ler_senha',
            },
          },
        },
        values: const <String, dynamic>{'password': ''},
        reveal: (_, _) async => 'senha-do-roteador',
      ),
    );
    await tester.tap(find.byTooltip('Mostrar'));
    await tester.pump();
    await tester.tap(find.byTooltip('Revelar valor atual do equipamento'));
    await tester.pumpAndSettle();
    expect(state.values['password'], 'senha-do-roteador');
    expect(find.text('senha-do-roteador'), findsOneWidget);
  });

  testWidgets('digitar mantém o foco e o texto', (tester) async {
    final state = await _pump(
      tester,
      const _Host(
        schema: <String, dynamic>{
          'properties': <String, dynamic>{
            'nome': <String, dynamic>{'type': 'string', 'title': 'Nome'},
          },
        },
        values: <String, dynamic>{'nome': ''},
      ),
    );
    await tester.enterText(find.byType(TextFormField), 'Loja');
    await tester.pump();
    expect(state.values['nome'], 'Loja');
    expect(
      tester.widget<EditableText>(find.byType(EditableText)).focusNode.hasFocus,
      isTrue,
    );
  });

  testWidgets('lista de itens compostos não vira texto editável', (
    tester,
  ) async {
    const redes = <Map<String, dynamic>>[
      <String, dynamic>{'id': 'a', 'ssid': 'Loja'},
    ];
    final state = await _pump(
      tester,
      const _Host(
        schema: <String, dynamic>{
          'properties': <String, dynamic>{
            'redes': <String, dynamic>{
              'type': 'array',
              'title': 'Redes',
              'items': <String, dynamic>{
                'type': 'object',
                'properties': <String, dynamic>{
                  'ssid': <String, dynamic>{'type': 'string'},
                },
              },
            },
          },
        },
        values: <String, dynamic>{'redes': redes},
      ),
    );
    expect(find.byType(TextFormField), findsNothing);
    expect(find.textContaining('Redes'), findsOneWidget);
    expect(state.values['redes'], redes);
  });

  testWidgets('opção trocada por fora aparece na lista', (tester) async {
    final state = await _pump(
      tester,
      const _Host(
        schema: <String, dynamic>{
          'properties': <String, dynamic>{
            'canal': <String, dynamic>{
              'type': 'string',
              'title': 'Canal',
              'enum': <String>['1', '6'],
            },
          },
        },
        values: <String, dynamic>{'canal': '1'},
      ),
    );
    state.replace(<String, dynamic>{'canal': '6'});
    await tester.pumpAndSettle();
    expect(find.text('6'), findsOneWidget);
    expect(find.text('1'), findsNothing);
  });

  test('número que não é número é apontado no campo', () {
    const campo = PluginSchemaField(
      name: 'porta',
      kind: 'integer',
      label: 'Porta',
    );
    expect(validatePluginField(campo, 'abc'), isNotNull);
    expect(validatePluginField(campo, '1.5'), isNotNull);
    expect(validatePluginField(campo, '15'), isNull);
  });

  test('lista obrigatória vazia é apontada', () {
    const campo = PluginSchemaField(
      name: 'dns',
      kind: 'list',
      label: 'DNS',
      required: true,
    );
    expect(validatePluginField(campo, <String>[]), 'Obrigatório');
    expect(validatePluginField(campo, <String>['1.1.1.1']), isNull);
  });

  test('padrão que o navegador não entende fica para o servidor', () {
    const campo = PluginSchemaField(
      name: 'nome',
      kind: 'string',
      label: 'Nome',
      schema: <String, dynamic>{'pattern': '(?i)[a-z]+'},
    );
    expect(validatePluginField(campo, 'Loja'), isNull);
  });
}
