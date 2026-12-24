import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/update/web_update_provider.dart';
import 'package:netmonitor_app/shared/widgets/confirm_action_dialog.dart';
import 'package:netmonitor_app/shared/widgets/update_notice_panel.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Avisa, na PWA, que a central foi atualizada com o painel aberto e oferece
/// recarregar. Nunca recarrega sozinho: pode haver um formulário em edição.
class WebUpdateBanner extends ConsumerWidget {
  const WebUpdateBanner({super.key});

  Future<void> _reload(BuildContext context, WidgetRef ref) async {
    final notifier = ref.read(webUpdateProvider.notifier);
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Recarregar o painel?',
      message:
          'O que você digitou e ainda não salvou nesta tela se perde. Se '
          'estiver no meio de uma edição, salve antes.',
      confirmLabel: 'Recarregar agora',
      cancelLabel: 'Agora não',
      tone: SemanticTone.primary,
      icon: Icons.refresh,
    );
    if (confirmed) await notifier.reload();
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final state = ref.watch(webUpdateProvider);
    if (!state.shouldShowBanner) return const SizedBox.shrink();
    return UpdateNoticePanel(
      icon: Icons.system_update_alt_outlined,
      message: state.failed
          ? 'A central não respondeu, e o painel não foi recarregado. Tente de '
                'novo em instantes.'
          : 'O NetMonitor foi atualizado para ${state.versionLabel}. Recarregue '
                'para usar a versão nova.',
      actionLabel: state.reloading ? 'Recarregando...' : 'Recarregar',
      onAction: state.reloading ? null : () => _reload(context, ref),
      onLater: state.reloading
          ? null
          : ref.read(webUpdateProvider.notifier).snooze,
    );
  }
}
