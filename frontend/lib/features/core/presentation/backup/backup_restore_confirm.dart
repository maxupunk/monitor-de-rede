import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/models/admin_models.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Palavra que o operador digita para trocar o banco inteiro.
const String restoreConfirmWord = 'RESTAURAR';

/// O que se perde e o que fica ao aplicar o backup, em uma frase por linha.
List<String> restoreImpact({required bool isFull}) => <String>[
  if (isFull) ...<String>[
    'Tudo o que existe hoje é apagado e trocado pelo conteúdo do backup: '
        'usuários, senhas, cadastros, histórico e logs.',
    'Você pode precisar entrar de novo, com um usuário e senha do backup.',
    'As senhas guardadas (equipamentos, bancos, destinos) só abrem se esta '
        'central usar a mesma ENCRYPTION_KEY da original.',
  ] else ...<String>[
    'Sites, redes, equipamentos, monitores, regras de alerta, VPN, DNS e '
        'ajustes de hoje são apagados e trocados pelos do backup.',
    'O histórico ligado a eles também é apagado: métricas, resultados, '
        'alertas e tarefas agendadas.',
    'Senhas e plugins só continuam nos equipamentos que forem os mesmos '
        'de hoje.',
    'Usuários e senhas de acesso não mudam.',
  ],
];

/// O que dá para fazer se a restauração não for a desejada.
///
/// [safetyCopy]: há um destino para o servidor guardar as configurações de
/// hoje antes de trocá-las.
String restoreWayBack({required bool isFull, required bool safetyCopy}) {
  if (!safetyCopy) {
    return 'O estado de hoje não é copiado antes. Se puder precisar dele, '
        'cancele e exporte um arquivo primeiro.';
  }
  return isFull
      ? 'Antes de trocar, o servidor tenta guardar no destino do plano só as '
            'configurações de hoje. Para poder voltar com histórico e '
            'usuários, cancele e baixe o banco completo primeiro.'
      : 'Antes de trocar, o servidor tenta guardar no destino do plano uma '
            'cópia das configurações de hoje: é por ela que se volta atrás. '
            'O histórico apagado não volta.';
}

/// Confirmação da restauração do NetMonitor, por arquivo ou por cópia do
/// destino. O banco completo exige digitar [restoreConfirmWord].
Future<bool> confirmBackupRestore({
  required BuildContext context,
  required BackupCountsResponse counts,
  required String source,
  required bool safetyCopy,
  List<String> warnings = const <String>[],
}) async {
  final confirmed = await showDialog<bool>(
    context: context,
    builder: (_) => _RestoreConfirmDialog(
      counts: counts,
      source: source,
      safetyCopy: safetyCopy,
      warnings: warnings,
    ),
  );
  return confirmed == true;
}

class _RestoreConfirmDialog extends StatefulWidget {
  const _RestoreConfirmDialog({
    required this.counts,
    required this.source,
    required this.safetyCopy,
    required this.warnings,
  });

  final BackupCountsResponse counts;
  final String source;
  final bool safetyCopy;
  final List<String> warnings;

  @override
  State<_RestoreConfirmDialog> createState() => _RestoreConfirmDialogState();
}

class _RestoreConfirmDialogState extends State<_RestoreConfirmDialog> {
  final TextEditingController _typed = TextEditingController();

  @override
  void dispose() {
    _typed.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final isFull = widget.counts.isFull;
    final ready =
        !isFull || _typed.text.trim().toUpperCase() == restoreConfirmWord;

    return AlertDialog(
      shape: RoundedRectangleBorder(borderRadius: AppTheme.borderRadius),
      icon: Icon(
        Icons.warning_amber_rounded,
        color: context.colorScheme.error,
        size: 32,
      ),
      title: Text(
        isFull
            ? 'Trocar o banco inteiro do NetMonitor?'
            : 'Trocar as configurações do NetMonitor?',
        textAlign: TextAlign.center,
      ),
      content: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 460),
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Text(
                'Backup: ${widget.source} '
                '(${formatInteger(widget.counts.totalRows)} registros)',
                style: const TextStyle(fontWeight: FontWeight.w700),
              ),
              const SizedBox(height: 10),
              NestedPanel(
                tone: SemanticTone.error,
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: <Widget>[
                    for (final line in restoreImpact(isFull: isFull))
                      Padding(
                        padding: const EdgeInsets.only(bottom: 6),
                        child: Text('• $line'),
                      ),
                    Text(
                      '• ${restoreWayBack(isFull: isFull, safetyCopy: widget.safetyCopy)}',
                      style: const TextStyle(fontWeight: FontWeight.w700),
                    ),
                  ],
                ),
              ),
              for (final warning in widget.warnings) ...<Widget>[
                const SizedBox(height: 8),
                NestedPanel(tone: SemanticTone.warning, child: Text(warning)),
              ],
              if (isFull) ...<Widget>[
                const SizedBox(height: 14),
                TextField(
                  controller: _typed,
                  autocorrect: false,
                  onChanged: (_) => setState(() {}),
                  decoration: const InputDecoration(
                    labelText: 'Digite $restoreConfirmWord para confirmar',
                    floatingLabelBehavior: FloatingLabelBehavior.always,
                  ),
                ),
              ],
            ],
          ),
        ),
      ),
      actions: <Widget>[
        TextButton(
          onPressed: () => Navigator.of(context).pop(false),
          child: const Text('Cancelar'),
        ),
        FilledButton(
          style: FilledButton.styleFrom(
            backgroundColor: context.colorScheme.error,
            foregroundColor: context.colorScheme.onError,
          ),
          onPressed: ready ? () => Navigator.of(context).pop(true) : null,
          child: const Text('Restaurar agora'),
        ),
      ],
    );
  }
}
