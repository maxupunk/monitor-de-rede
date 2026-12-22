import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/features/servers/providers/docker_provider.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Roda uma ação do Docker e diz o resultado: sucesso em SnackBar, falha num
/// diálogo por cima de tudo (ver [showDockerActionError]).
///
/// É o ponto único do retorno das ações: quem chama só usa o `true`/`false`
/// para seguir (fechar o formulário, recarregar o detalhe).
Future<bool> runDockerAction(
  BuildContext context,
  Future<bool> Function(DockerNotifier docker) action, {
  String? success,
}) async {
  // Capturados antes do await: a tela que pediu pode fechar no meio, e a
  // falha precisa aparecer mesmo assim.
  final container = ProviderScope.containerOf(context, listen: false);
  final navigator = Navigator.of(context, rootNavigator: true);
  final messenger = ScaffoldMessenger.maybeOf(context);

  final ok = await action(container.read(dockerProvider.notifier));
  if (ok) {
    if (success != null && (messenger?.mounted ?? false)) {
      messenger!.showSnackBar(SnackBar(content: Text(success)));
    }
    return true;
  }
  if (navigator.mounted) {
    await showDockerActionError(
      navigator.context,
      container.read(dockerProvider).actionError ??
          'Operação Docker não concluída.',
    );
  }
  return false;
}

/// A falha de uma ação, com a mensagem inteira. Um SnackBar ficaria escondido
/// atrás das folhas e diálogos, e sumiria antes de se ler o que fazer.
Future<void> showDockerActionError(BuildContext context, String message) {
  return showDialog<void>(
    context: context,
    builder: (dialogContext) => AlertDialog(
      shape: RoundedRectangleBorder(borderRadius: AppTheme.borderRadius),
      icon: Icon(Icons.error_outline, color: dialogContext.colorScheme.error),
      title: const Text('Não deu certo'),
      content: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 440),
        child: SingleChildScrollView(child: Text(message)),
      ),
      actions: <Widget>[
        FilledButton(
          onPressed: () => Navigator.of(dialogContext).pop(),
          child: const Text('Entendi'),
        ),
      ],
    ),
  );
}
