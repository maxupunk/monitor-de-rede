import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// O que um usuário sem permissão vê nos cartões de IA: a configuração atual,
/// sem um formulário que a central recusaria ao salvar.
class AiSettingsReadOnly extends StatelessWidget {
  const AiSettingsReadOnly({super.key, required this.rows});

  final List<(String, String)> rows;

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        const NestedPanel(
          tone: SemanticTone.info,
          child: Text('Apenas administradores podem alterar a configuração.'),
        ),
        const SizedBox(height: 12),
        for (final (label, value) in rows)
          Padding(
            padding: const EdgeInsets.only(bottom: 8),
            child: KeyValueRow(label: label, value: value),
          ),
      ],
    );
  }
}
