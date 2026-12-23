import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/ai/utils/ai_chat_logic.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// O resumo de um acesso a equipamento diz que ele muda a configuração?
bool isDeviceWriteRequest(String toolName, String summary) =>
    isDeviceAccessTool(toolName) &&
    summary.toUpperCase().contains('ALTERA O EQUIPAMENTO');

/// Alerta obrigatório antes de aprovar um `ToolKind::DeviceAccess` (ADR 012),
/// no cartão do chat e no aviso que aparece nas outras telas.
class AiDeviceAccessWarning extends StatelessWidget {
  const AiDeviceAccessWarning({super.key, required this.write});

  final bool write;

  @override
  Widget build(BuildContext context) {
    final semantics = context.semanticColors;
    final foreground = write ? semantics.onError : semantics.onWarningContainer;
    return Container(
      padding: const EdgeInsets.all(10),
      decoration: BoxDecoration(
        color: write ? semantics.error : semantics.warningContainer,
        borderRadius: BorderRadius.circular(10),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Icon(
            write ? Icons.dangerous_outlined : Icons.warning_amber_outlined,
            size: 18,
            color: foreground,
          ),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              write
                  ? 'A IA pode errar (alucinar). Este comando ALTERA a configuração do equipamento — revise antes de aprovar.'
                  : 'Acesso real ao equipamento, só leitura. A IA pode interpretar errado o que ler.',
              style: context.textTheme.bodySmall?.copyWith(
                fontWeight: FontWeight.w700,
                color: foreground,
              ),
            ),
          ),
        ],
      ),
    );
  }
}
